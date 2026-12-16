# quota_ops：把逻辑硬限、局部额度和共享账本分开测

按仓库 [统一协议](../../../../docs/benchmarks/README.md) 运行。仅支持同时提供
`shared-book` 和 `sharded` 的 Linux 宿主，入口不启用 `inspect-ext`。
示例的双核编号请按可用物理核调整；两次运行是两个独立结果，不能互作配对样本。

```sh
out="$(mktemp -d)"
python3 scripts/bench.py run -p allocx-quota --bench quota_ops --variant native --part all \
  --size smoke --out "$out/one"
python3 scripts/bench.py verify --input "$out/one"
python3 scripts/bench.py run -p allocx-quota --bench quota_ops --variant native --part all \
  --size smoke --threads 2 --cpus 0,1 --out "$out/two"
python3 scripts/bench.py verify --input "$out/two"
```

## 每个回合做什么

每个 worker 重放同一个种子的请求序列，按 8 字节对齐，大小从 8、16、…、64 B 中取。
`W` 为 1–16 个实际 worker；16 个 lane 或注册槽的编译期容量不变。
`N` 为每个 worker 的回合数：smoke 128，small 4096，`--items` 接受 1–65536，
不支持 full。每次迭代分母是 **W × N 个完整回合**，并非单次分配、CAS 或账本更新。

| case_id | candidate | reference | 回合及校验 |
|---|---|---|---|
| `quota.global.v1` | ShardedQuota，GLOBAL | W=1 用 Cell Quota；否则 SpinLock 包住整个 Quota | 申请、归还；全部成功 |
| `quota.resize.v1` | 同上 | 同上 | 申请、扩大 64 B、缩回、归还；两次复制一个标记字节，核对缩回后的内容 |
| `quota.credit.v1` | ShardedQuota，低/高水位 128 B/2 块与 256 B/4 块 | 同一实现，GLOBAL | 申请、原 lane 归还；全部成功；每批从空缓存起步，批内保留额度 |
| `quota.sweep.v1` | 同上 | 同上 | 持有小块，再申请整份字节预算，必须因超限拒绝，然后释放小块；两侧恰好 1/2 的申请失败 |
| `quota.rebuild.v1` | 每 worker 一个端口，共用 SharedBook | W=1 用 Local Book；W>1 只报绝对值 | 预留暂存字节和 8 B 元数据，标记开始，仅提交元数据，再归还；无下游存储操作 |

前四项都用显式 System，同一配对内总限额相同（1024 × W B、16 × W 块），
而不是把每个 lane 当作独立配额。压力请求本身合法，只因尚有活块才失败；
这使缓存侧能走收集额度后的重试路径。每个 worker 至多持有一个小块；
额度留足余量，意外拒绝会使运行失败，不据此承诺一般竞争下绝无保守拒绝。
统一 resize 按客户净增长计费，底层为标准申请、复制、归还路径，不测原生 realloc。
账本回合用独立的两轴预算（暂存 64 × W B、元数据 8 × W B），不等价于申请实际内存。
本地账本不可跨线程共享，独立本地账本也不能强制共享总额，因此不拿它拼接并发参考。

每批新建夹具，预先生成输入、绑定端口并固定 worker，完成同步后取最早开始到最晚结束的
单个墙钟区间，排除建线程、绑核、建账、观察和回收。包含真实操作、拒绝类型和结果摘要检查。
SpinLock 的临界区含 System 调用；其结果是组合路径差异，不能反推某条原子指令的耗时。
各 worker 结束后查清账，SpinLock 靠同时重新占满两维预算验证；账本还核对每个回合三次
状态转移、注册/注销和最终停止准入的序号。不得把不同 W 的结果解释成固定总额扩展性测试。

## 非计时证据

- `credit` 和 `sweep` 独立重放两侧，记录 join 后和 `reclaim_idle` 后的 live / cached /
  global 两维快照。空闲信用不是驻留内存；回收归还的是额度，不是物理页。
  并发 sweep 的信用分布依赖交错，只检验守恒、范围和最终清空，不把它混入确定性摘要。
- `rebuild` 独立重放，分轴记录峰值借记、峰值持有和最终借记。两轴不可相加；
  峰值来自账本，不是各 worker 峰值之和。
- `quota.boundary.v1` 是固定规模的串行探针，使用第一个指定 CPU，不计入吞吐。
  在同根不同 lane 验证块数和字节拒绝，再在 Quota 套 Overlap 上验证外层块数、
  外层字节和内层暂存拒绝。每段的 step 从 0 起算，先成功保有一个块；失败不返还新的 owner，
  不增加活账，原标记仍可读。内层暂存拒绝后缩小一字节重试，单独记录双块重叠峰值、
  已拒绝的尝试峰值和真实获准的暂存峰值。最后验证固定 Inspect 缓冲的完整与截断结果、
  观察无副作用及释放后排空。
