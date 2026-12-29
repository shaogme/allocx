# integration_paths：一次 Vec 扩容，四个会拒绝它的预算边界

本套件只回答跨包问题：逻辑额度够用时，实际移动还能在哪一层失败？
沿门面公开 API 组合 `Vec<u64> → Quota → Overlap → Arena<Bump, 2> →
BudgetedExtents → VmSource<Flat>`。后四个预算维度由同一份本地 `Book<3>`
在端点、租约和 VM 三处独立记账。不是任一叶包的净开销，也不替代 Hash 的重建实验。

按[统一协议](../../../docs/benchmarks/README.md)在 Linux x86_64 或 aarch64 上单线程运行。
构建只启用 `arena,quota,source,vec,vm`。不需要诊断特性，账本本身就是待测路径。

```sh
out="$(mktemp -d)"
python3 scripts/bench.py run -p allocx --bench integration_paths --variant layered \
  --part resize --size smoke --out "$out/resize"
python3 scripts/bench.py verify --input "$out/resize"
```

## 轨迹与判据

每轮使用新映射。先按种子写满 N 个 u64（smoke 256，small 16,384，
`--items` 为 1 到 524,288；没有 full 判据）。记旧请求 O = 8N 字节，设段长
T = max(本机页长, next_power_of_two(2O))。预留 3T 地址，给两段 T 对齐的租约留足余量。
第一次租约容纳旧块；调用一次 `try_reserve_with(T/8 - N, ReservePolicy::exact())`，需要完整的新段。
逻辑配额只有 T 字节、1 块，按净增长记账。下游则先获取暂存许可，再申请新块，
复制旧前缀并释放旧块。验证地址、实际容量、全部元素、每轴拒绝数、峰值及释放结算。

| case_id | 限制变化 | 预期 |
| --- | --- | --- |
| `integration.resize.v1` | 暂存 T、重叠 O+T 且 2 块、租约与激活各 2T | 迁移成功；客户只持有 T，重叠持有峰值 O+T |
| `integration.reject-transient.v1` | 仅暂存降至 T−1 | 不进入重叠预留 |
| `integration.reject-overlap.v1` | 仅重叠降至 O+T−1 | 暂存已获准，尚未申请第二段 |
| `integration.reject-retained.v1` | 仅租约降至 2T−1 | 重叠已预留，VM 未激活第二段 |
| `integration.reject-committed.v1` | 仅激活降至 2T−1 | 租约已预留但未交付；逐层撤销 |

只有成功案例计时，分母是一次 reserve。绝对耗时包含真实 VM 查段与激活、复制触页、
归还旧请求和预算操作。映射准备、预填、读账本、校验及销毁均在计时窗外。
没有等价的标准库参考。四条失败轨各仅尝试一次 reserve：`completed=0`、
`returned=0`（没有传入待插入的元素），原指针、内容及活字节必须不变。

空间轨单独重放五条轨迹，记录 prefill、resize、drop、trim、reclaim、close。
`peak` 的 `*_charged` 包括已准入但未结算的持有，`*_held` 只计确认持有。
这些轴不能求和。Vec 析构后逻辑请求归零，后续沿用该端点的最终余额；租约归还前
主动回收必须返回 0。trim 归还整段但不降低激活量，reclaim 才能将其降至 0，
最后关闭并销毁 VM，验证账本清空。`committed` 不是 RSS，`vm_metadata`
只计传入的 PageState 切片，不含内核页表、夹具及账本本身。

## Live grants: completed build and separate refusal boundaries

```sh
python3 scripts/bench.py run -p allocx --bench live_grants --variant buddy-slab \
  --part growth --size small --out /tmp/allocx-grants-run
python3 scripts/bench.py verify --input /tmp/allocx-grants-run
```

The fixed smoke/small matrix compares the same Vec with its default excess-allowing policy to exact-only doubling
(`geometric-exact`) and per-item minimum+exact reserve (`exact`) with the **same values**.
The extra space-only `grant-exact-control` caps the first grant and uses
exact reserve so its requests and refusal point match `exact`. Each trace
starts at 128 × 24 bytes; the seven stops bracket usable and geometric
boundaries. The two small-payload traces instead start at three slots and
end at 64 values (byte or 64-byte aligned). Direct Buddy and
Quota → FixedPools<1> → AllocMutex → Buddy use private 64 KiB roots.
The latter intentionally stages a new registration even within one order.

One logical timing unit is vector construction plus the whole append
sequence. A batch reuses its endpoint, not its vector. Fixture preparation,
prefix checks, digest and destruction are outside each clock span.
Pressure and single-slot Slab run **only** on the space and failure tracks.
The 15 background blocks of 4096 bytes are not charged to the vector's
live-request field. Failure steps are zero-based and cause identifies the
policy as well as the actual error. A rejected reserve has not consumed an
item; only a failing push returns one. Refusal never competes on elapsed time.

The untimed pass separately counts successful resize transitions and
address changes. Copied bytes count the complete initialized prefix at each
move, including representation padding, not cache traffic. The retained
peak is the fixed backing root, not RSS. The size of a one-entry directory
bucket is a type measurement, not an allocation by the windowed pool.
Suite binary size includes every arm and the harness, not per-arm code size.
These same-version policy comparisons do not measure the cost of a source change.
Compare to a separately built old Vec/GrantedVec using matched policies before claiming a speed change.

## collection_adapters：同域原生路径 vs 构造宏／Serde

```sh
python3 scripts/bench.py run -p allocx --bench collection_adapters --variant stream \
  --part adapters --size small --cpu 14 --seed 7 --pairs 8 --out /tmp/collection-adapters
python3 scripts/bench.py verify --input /tmp/collection-adapters
```

七条配对轨迹分别比较四项 vec 字面量、重复填充、格式化、B+／Swiss 的读和写。参考实现显式地在 **同一 HostSystem、同一 builder、相同预留和输入** 上执行；输出端分别通过同一 JSON serializer 对逻辑项写入滚动摘要，输入端将相同的逻辑对交给 MapDeserializer 或原生逐项插入。两者都包括构建及销毁，不声称测量网络或文本解析。smoke 为 16 项，small 为 128 项（固定四项字面量和单次格式化除外）。`serde_costs` 另在受控端点对照实际峰值、注入拒绝的位置、比较／散列与析构次数；不是给任意用户回调作无分配或实时保证。
