# 哈希表重建：压缩临时索引，保留两块方案为独立实验

**默认采用 H1，保留第三块。** 在 64 位 Swiss 的常见增长台阶上，Map/Set 的临时索引减少 50% 或 75%，整个表的重建峰值减少 6.03%–15.44%，不改变常驻布局。H2 可把部分重建降到两块，但从 8 个活项大跳到 131,072 槽的典型耗时约为 H1 的 **2.84 倍**，且不能覆盖所有类型。它只作为可在副本应用的补丁，不进入库、默认特性或可选特性。

依据《allocx 哈希表：先压缩迁移槽号，再验证能否省掉第三块》（工作区 `docs/plans/allocx-hash-compact-rehash.zh-CN.md`，SHA-256 `fa201c484cfc31efc9d35fbdfe9856d23d2d218c26077fdf0d6b89c393dded39`）第 4–6 节实施。基线 A 为 `4106318ac35584d8a952ec445610d3780f12b76f`。契约见 [RFC 0007](../rfcs/RFC-0007-hash-collections.md)。未改哈希策略、探测、装载限制、清理时机或 `try_reserve(k)` 的承诺；未引入完整 hash 缓存、增量迁移或分段表。

## 搬移协议与边界

- **H1。** [storage.rs](../../crates/allocx-hash/src/storage.rs) 的私有 `IndexPlan` 按新表物理槽数 M 的最高槽 `M−1` 选宽，不看 n、公开容量、Chained 的头数 H 或入边令牌。n=0 无索引。其余选择能容纳最高槽的最窄原语，等宽时复用 `usize`。最后一个槽可以是 `0xffff`；全 1 不是哨兵。
- 先算主块和临时数组的精确请求，再依次由同一个分配器申请。每次重建只分派一次搬移循环。不变的源活位迭代器给出 n 个位置；规划时仅声明目标元数据，每次占据唯一空槽，把返回的真实槽号检查后写入 `MaybeUninit<I>`。任一散列回调 panic 时，两个 guard 只归还原始块；分配失败不会重试，不改变旧表。核对全数写完后，按同序读取记录并无损扩宽，逐对搬移。首次读出旧所有者后没有新哈希、分配或可失败转换。发布后按原请求归还旧壳和临时块。
- **H2。** [独立补丁](../../scripts/hash-rehash/two-block.patch) 按**旧表**最高槽选宽。在第一次申请前确认 K 或 V **单个**槽足够大。规划时以非对齐整数写入目标 j 内的源号 i，绝不按 K/V 解读临时字节；不够大直接走 H1。核对源项和目标活位数后，按目标活位读出局部 i，再把旧项移到 j，不会覆盖尚未消费的另一项。这里多一次目标计数扫描，随后按目标顺序读旧块。未利用 padding 拼接两数组，未扩大主块、释放子指针或依赖可失败的缩尾。
- [两块测试](../../scripts/hash-rehash/two_blocks.rs) 证明 Map/Set、两后端、仅值可用、3 字节非对齐键或值、128 B 对齐的非 Copy 值可以搬移。两个 1 字节字段、双 ZST，或 131,072 槽缩容时 1+3 字节的分离数组必须回退；两块预算下此时返回错误且旧表有效。H2 的测试只适用于打补丁的副本，不能用它代替 H1 的三块契约测试。

## 请求账本（B，不是 RSS）

表本身成功重建的峰值为 `B_old + B_new + n × w`。下表采用 u64 键、Map 的 u64 值，先预留 n、填满，再插入第 n+1 项。C 为默认 `TphtChained`。三版均实际运行 [rehash audit](../../crates/allocx-hash/examples/rehash.rs)，每版 19 组 × 3 种子。按独立布局公式复核所有 171 行的每次申请、释放、大小、对齐和峰值；两主块、目标几何、墓碑、最长链、spill 与旧项 Hash 次数一致。Hash 计数是散列器构造数，扣除插入新键的一次；每次重建迁移 n 项，不代表硬件拷贝字节数。

| 夹具 | n | 目的槽 | 旧块 → 新块 | A 峰值 | H1 每项 | H1 峰值 | H2 峰值 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Swiss Map | 14 | 32 | 272 → 544 | 928 | 2 | 844 | 816 |
| Swiss Set | 14 | 32 | 144 → 288 | 544 | 2 | 460 | 432 |
| Swiss Map | 28,672 | 65,536 | 557,056 → 1,114,112 | 1,900,544 | 2 | 1,728,512 | 1,671,168 |
| Swiss Set | 28,672 | 65,536 | 294,912 → 589,824 | 1,114,112 | 2 | 942,080 | 884,736 |
| Swiss Map | 57,344 | 131,072 | 1,114,112 → 2,228,224 | 3,801,088 | 4 | 3,571,712 | 3,342,336 |
| Swiss Set | 57,344 | 131,072 | 589,824 → 1,179,648 | 2,228,224 | 4 | 1,998,848 | 1,769,472 |
| C Map | 123 | 254 | 2,216 → 4,424 | 7,624 | 2 | 6,886 | 6,640 |
| C Set | 123 | 254 | 1,200 → 2,392 | 4,576 | 2 | 3,838 | 3,592 |
| C Map | 42,595 | 65,532 | 766,592 → 1,140,672 | 2,248,024 | 2 | 1,992,454 | 1,907,264 |
| C Set | 42,595 | 65,532 | 417,088 → 616,416 | 1,374,264 | 2 | 1,118,694 | 1,033,504 |
| C Map | 42,719 | 65,786 | 768,768 → 1,145,024 | 2,255,544 | 4 | 2,084,668 | 1,913,792 |
| C Set | 42,719 | 65,786 | 418,248 → 618,736 | 1,378,736 | 4 | 1,207,860 | 1,036,984 |

以 Swiss Map 第 57,345 次插入为例：

- A：索引 `458752@8`，至少 3,801,088 B / 3 块。H1：索引 `229376@4`，至少 3,571,712 B / 3 块。H2：索引借用目标槽，至少 3,342,336 B / 2 块，终态与其余版本均为 2,228,224 B。
- 三版重新跑原计划附录探针，分别施加 2 块和 3 块限制，交叉 3,342,335 / 3,342,336 / 3,571,711 / 3,571,712 / 3,571,713 / 3,801,087 / 3,801,088 / 3,801,089 B。48 个额度结果符合上述阈值。H1 少 1 B 或仅 2 块时，第三次申请被拒；该次**尝试**达到 3,571,712 B，成功存活峰值仅 3,342,336 B，暂存主块归还、原输入恢复，旧容量和键值不变。
- 重放 `growth` 180 行、`reserve` 360 行，A/H1 除峰值外所有字段相同。按原始等预算 `N × (17 或 9) + 16`，`growth-equal` 仍全部在填充期拒绝，45/180 行完成更长前缀，均在 Chained；`equal` 360 行两版完全相同，192 行完成、138 行预留拒绝、30 行轮换拒绝。被拒轨迹不参与计时。压缩临时数组不能解决预算不足以容纳两个主块的问题。
- 以上是客户请求账本。Buddy 可能向上取整，Arena 逻辑释放不一定回退游标，布局路由也可能改变；不能推导任意分配器的物理峰值或成功集合单调改善。

## 同机配对结果

Linux 6.18.64，x86_64 GNU，虚拟机报告 AMD EPYC 9V74，固定虚拟 CPU 8，宿主未独占；rustc 1.100.1（20ddd0171），LLVM 23.1.5，release、all-features，Swiss 启用 SSE2。A 与 H1 使用同一版驱动。每组先 A/A 6 对再交替 AB/BA 20 对。对内每个种子先取 B/A，三种子取中位数，再以**进程对**为单位做 10,000 次中位数 bootstrap，报告中位数与 95% 区间，小于 1 更快。保留所有完成的配对，包括运行中受其他验证影响的轮次；不使用耗时阈值剔除数据。VM 未提供独占和逐事件抢占归因，首轮整轨第 18 对与一次单步账本采集有重叠。区间仅描述本机此次试验。

**决策口径。** 用预设的 Swiss Map/Set 整轨和 n=28,672 / 57,344 的四项常见重建，分别参考 1.05 / 1.10 的区间上界。这是方案建议，不是仓库统一发布标准。首轮 Swiss Map 整轨上界 1.065，A/A 上界 1.127，未直接通过。只运行 Swiss 的独立复测（A/A 12 对、AB/BA 60 对）两项上界均不超过 1.035；四项常见重建最大上界 1.074。**这一口径通过；不是所有小表、稀疏、宽值或 p99 指标均达标。** Chained 仍是实验后端。

### 整轨和正常操作

[replay batch](../../crates/allocx-hash/examples/replay.rs) 使用 ModelAllocator + Quota + 关闭注入的 FaultInjectingAllocator。排除填表，只计 20,000 次删除、插入、命中、缺失组成的轮换，含结果核验、申请计数和发生重建时的几何记录。N=16,384 / 65,536，名义 75% / 87.5% / 95%，普通和热点，种子 1/2/3。每种子累计 12 轨共 240,000 次轮换；吞吐为该轮数除以各侧种子总时间的中位数，不等于配对比值的倒数。C95/C975 是两种密度，s 选短链头配置。

| 后端 | 百万轮换/秒 A → H1 | H1/A 耗时比 [95%] |
|---|---:|---:|
| c95-map | 1.83 → 1.84 | 0.984 [0.952, 1.009] |
| c95-set | 1.92 → 1.91 | 1.003 [0.978, 1.017] |
| c95s-map | 2.66 → 2.68 | 0.985 [0.959, 1.009] |
| c95s-set | 2.79 → 2.79 | 0.982 [0.953, 0.998] |
| c975-map | 1.82 → 1.84 | 0.982 [0.968, 1.001] |
| c975-set | 1.91 → 1.90 | 1.006 [0.998, 1.021] |
| c975s-map | 2.63 → 2.65 | 0.986 [0.956, 1.016] |
| c975s-set | 2.74 → 2.74 | 1.008 [0.976, 1.041] |
| swiss-map | 5.62 → 5.41 | 1.038 [1.002, 1.065] |
| swiss-set | 6.37 → 6.36 | 0.989 [0.957, 1.009] |
| swiss-map（复测） | 5.88 → 5.87 | 0.999 [0.954, 1.030] |
| swiss-set（复测） | 6.48 → 6.68 | 0.995 [0.946, 1.035] |

另跑 Swiss `timing`，同样 A/A 6 对、AB/BA 20 对。只取监测到零重建的 21 个场景，每侧每种容器 420 行，每行每种操作 20,000 次。先算每行的 p50/p99 再分别取跨行中位数（ns），不是混合总体分位数。逐次计时含时钟开销，不把小幅抖动解读成查找算法改变。

| 版本 | 删除 | 插入 | 命中 | 缺失 |
|---|---:|---:|---:|---:|
| A Map | 60 / 120 | 60 / 160 | 60 / 190 | 40 / 100 |
| A Set | 70 / 120 | 60 / 140 | 50 / 160 | 40 / 90 |
| H1 Map | 60 / 110 | 60 / 150 | 51 / 181 | 40 / 100 |
| H1 Set | 70 / 101 | 60 / 110 | 50 / 160 | 40 / 90.5 |

### 单步重建

时间只包含触发重建的公开调用，不含建表与事后逐键校验。计时使用 ModelAllocator，不开请求日志与 Hash 计数。每侧每夹具 20 进程 × 3 种子 × 3 次 = 180 样本。配对时先对进程内同种子的 3 次取中位数。绝对时间列为全部样本 p50 / p95（μs），不报 p99.9。最后一列来自独立的 H1/H2 配对，分母是该次同轮 H1，不是第一组 H1 的汇总值。

| 夹具（末尾是 n） | A | H1 | H1/A [95%] | H2/H1 [95%] |
|---|---:|---:|---:|---:|
| chained-map-123 | 26.69 / 31.22 | 27.60 / 49.60 | 1.032 [1.025, 1.084] | 1.001 [0.966, 1.028] |
| chained-map-42595 | 9847.77 / 11390.86 | 9811.78 / 10627.23 | 0.995 [0.976, 1.027] | 1.043 [1.031, 1.049] |
| chained-map-42719 | 9869.53 / 12514.32 | 9922.95 / 11144.84 | 1.011 [0.981, 1.030] | 1.041 [1.026, 1.057] |
| chained-set-123 | 26.06 / 30.18 | 25.49 / 27.64 | 0.974 [0.965, 1.019] | 1.007 [0.967, 1.025] |
| chained-set-42595 | 9549.88 / 11255.07 | 9488.55 / 10328.58 | 0.996 [0.967, 1.014] | 1.021 [1.002, 1.030] |
| chained-set-42719 | 9533.95 / 11380.66 | 9541.57 / 10852.44 | 0.999 [0.996, 1.009] | 1.013 [1.003, 1.028] |
| swiss-aligned-3584 | 827.65 / 979.72 | 850.24 / 966.29 | 1.052 [0.977, 1.143] | 1.005 [0.971, 1.038] |
| swiss-cleanup-40 | 2.85 / 3.21 | 2.92 / 3.20 | 1.036 [0.994, 1.074] | 0.948 [0.844, 1.003] |
| swiss-expensive-28672 | 3521.01 / 3672.79 | 3497.11 / 3883.11 | 0.992 [0.984, 1.003] | 0.989 [0.951, 1.001] |
| swiss-jump-8 | 69.27 / 83.82 | 72.29 / 101.80 | 1.034 [0.971, 1.144] | 2.841 [2.682, 2.940] |
| swiss-map-14 | 1.41 / 2.19 | 1.53 / 2.25 | 1.007 [0.954, 1.212] | 1.112 [0.967, 1.230] |
| swiss-map-28672 | 1244.98 / 1366.25 | 1247.04 / 1358.28 | 1.006 [0.971, 1.041] | 0.989 [0.876, 1.042] |
| swiss-map-57344 | 2648.63 / 3094.71 | 2659.56 / 2886.77 | 0.989 [0.965, 1.056] | 0.992 [0.851, 1.010] |
| swiss-set-14 | 1.14 / 1.41 | 1.32 / 1.64 | 1.179 [1.093, 1.259] | 1.217 [1.135, 1.282] |
| swiss-set-28672 | 1029.03 / 1120.33 | 1032.49 / 1116.35 | 0.999 [0.980, 1.038] | 0.971 [0.762, 1.014] |
| swiss-set-57344 | 2151.58 / 2374.97 | 2144.62 / 2348.37 | 0.997 [0.972, 1.073] | 0.966 [0.848, 0.981] |
| swiss-shrink-8 | 277.18 / 317.47 | 134.79 / 167.47 | 0.487 [0.483, 0.503] | 0.572 [0.559, 0.590] |
| swiss-u32-28672 | 1066.25 / 1163.81 | 1084.47 / 1196.57 | 1.031 [1.001, 1.073] | 0.996 [0.883, 1.018] |
| swiss-wide-3584 | 987.52 / 1149.93 | 1010.30 / 1467.59 | 1.018 [1.006, 1.073] | 1.028 [0.991, 1.068] |

- `jump` 与 `shrink` 在 16、131,072 个槽之间来回；`cleanup` 以 16 个墓碑触发同尺寸清理。`wide` 的值是 256 B，`aligned` 另施加 128 B 对齐，`expensive` 做 24 轮混合。H2 对大跳不利，对反向稀疏缩容有利，不能拿缩容收益抵销扩容尾部成本。
- 交错大表时，14 键 Swiss Set 的 H1 配对中位数约慢 18%，混合夹具第一版也有同向结果（1.186）。隔离小表连续重复（`tiny`，128 次/种子，追加 A/A 60 对、AB/BA 160 对）后 Map 381→411 ns、Set 371→400 ns，两项配对中位数均约 1.055。单独试过给 `IndexPlan::new` 加 `#[inline]`（80 对），比值仍为 1.092 / 1.077，未保留。不能把混合场景差异全部归因于单次分派；静态布局和小表固定成本仍需关注。
- GNU `size -A` 的 `.text`：`replay` 384,915→389,571 B（+1.21%），包含多种 K/V 与审计单态化的 `rehash` 446,723→468,963 B（+4.98%）；H2 试验版进一步到 513,523 B。这是具体可执行文件，不是每个使用者都要付的固定开销。

## 正确性与复跑

[边界与所有权测试](../../crates/allocx-hash/tests/rehash.rs) 强制占用 Swiss 槽 65,535、稀疏跳档与反向缩容；Chained 四种配置均覆盖 65,532 和 65,786 槽，区分目的槽与边号。按物理源序列重放普通插入并核对目标顺序和地址唯一性。两后端逐项在创建、写入、完成和析构 hasher 时触发 panic，核对旧地址、内容、活块和所有者析构，再重试。原有差分、故障注入、墓碑、spill、借用和消费测试仍运行。2³² 两侧及越界布局是纯选择器测试，不是巨量实分配。

本机结果（含 doctest）：默认和仅 simd 各 25，tpht-chained + diagnostics 33，全特性 debug / release / stable 各 34。stable 也是 1.100.1。严格来源 Miri：x86_64 26（选择器 1 + 集成 25），i686 解释执行 5 项专项。AArch64 Linux、i686 Linux、Windows x86 MSVC / x64 MSVC / x64 GNU 交叉检查全部本 crate 目标；thumbv6m、thumbv7em 软硬浮点只检查库。非原生平台不宣称运行通过。隔离 H2 测试：release 5 项，严格 Miri 6 项（含旧项散列 panic 和地址核对）。无新增生产依赖和并发状态，无需新的 Loom 模型。

`check-hash.sh` 需要已安装的 thumbv6m 目标和 nightly Miri。以下从本变更仓库根目录运行；H2 **只应用到临时归档副本**。将 CPU 8 换成可用的固定核。

```sh
set -eu
sh scripts/check-hash.sh
sh scripts/check-dependencies.sh
sh scripts/check-compile-fail.sh
sh scripts/check-no-alloc-link.sh
MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked \
  --target i686-unknown-linux-gnu -p allocx-hash --all-features --lib --test rehash -- \
  scratch_uses_the_whole_unsigned_slot_domain hasher_unwind_does_not_transfer_payloads \
  rehash_two_zero_sized_arrays_without_losing_logical_owners \
  reserved_insertions_share_a_home_without_new_requests placement_agrees_with_replaying_source_slots

t=$(mktemp -d)
mkdir "$t/a" "$t/h2"
git archive 4106318ac35584d8a952ec445610d3780f12b76f | tar -x -C "$t/a"
git archive HEAD | tar -x -C "$t/h2"
c=crates/allocx-hash
cp "$c/Cargo.toml" "$t/a/$c/"
cp "$c/examples/replay.rs" "$c/examples/rehash.rs" "$t/a/$c/examples/"
(
  cd "$t/h2"
  git apply --unidiff-zero scripts/hash-rehash/two-block.patch
  cp scripts/hash-rehash/two_blocks.rs "$c/tests/"
  cargo test --locked -p allocx-hash --release --all-features --test two_blocks
  export MIRIFLAGS=-Zmiri-strict-provenance
  cargo +nightly miri test --locked -p allocx-hash --all-features --test two_blocks
  cargo +nightly miri test --locked -p allocx-hash --all-features --test rehash -- \
    hasher_unwind_does_not_transfer_payloads rehash_two_zero_sized_arrays_without_losing_logical_owners \
    placement_agrees_with_replaying_source_slots
)
build() {
  CARGO_TARGET_DIR="$t/$2-out" cargo build --manifest-path "$1/Cargo.toml" \
    --locked -p allocx-hash --release --all-features --examples
  "$t/$2-out/release/examples/rehash" audit > "$t/$2.csv"
}
build "$t/a" a
build . h1
build "$t/h2" h2
a="$t/a-out/release/examples"
b="$t/h1-out/release/examples"
c="$t/h2-out/release/examples"
tool=scripts/bench-hash-rehash.py
python3 "$tool" audit "$t/a.csv" "$t/h1.csv" "$t/h2.csv"
python3 "$tool" run batch "$a" "$b" "$t/full" --cpu 8
python3 "$tool" run swiss "$a" "$b" "$t/swiss" --aa 12 --rounds 60 --cpu 8
python3 "$tool" run ops "$a" "$b" "$t/ops" --cpu 8
python3 "$tool" normal "$t/ops"
python3 "$tool" run step "$a" "$b" "$t/step" --cpu 8
python3 "$tool" run step "$b" "$c" "$t/reverse" --cpu 8
python3 "$tool" run tiny "$a" "$b" "$t/tiny" --aa 60 --rounds 160 --cpu 8
for matrix in full swiss step reverse tiny; do
  python3 "$tool" summary "$t/$matrix"
done
for version in "$a" "$b"; do
  for track in growth growth-equal reserve equal; do
    taskset -c 8 "$version/replay" 20000 "$track" audit > "$version/$track.csv"
  done
  size -A "$version/replay" "$version/rehash"
done
```
