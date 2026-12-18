# `allocx-rangemap`：有限半开区间上的单值映射

直接使用 `allocx_rangemap::{RangeMap,RangeSet}`，或只打开门面的 `rangemap` 特性。
生产 `no_std`、禁止 unsafe，只经 Core 和默认 B+ 有序树申请显式分配域；不要求 A 可复制。
`rangemap = 1.9.0` 仅作开发比较。这里不提供任意重叠记录的 interval tree、闭区间、无界范围或全局容量查询。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| rangemap.new | `RangeMap/RangeSet::new_in, allocator, is_empty, segment_count, NewIn, AllocatorAware` | 基础 | 空构造不申请。段数不是覆盖点数，表不把节点余量作为可插段数。 | present | exported | experimental | SRC,RUN,TARGET | COLL-HANDLE,C5 | SAFE-RANGEMAP |
| rangemap.get | `RangeMap::value_at, segment_at, segments, SegmentRef; RangeSet::contains_point, ranges` | point: K: Ord | 已有段按起点升序；点命中须小于段尾。不复制端点或值。 | present | exported | experimental | SRC,RUN,MIRI | ORDERED-RANGE | SAFE-RANGEMAP |
| rangemap.window | `overlapping, intersects, gaps_within, Overlapping, Gaps, InvalidBounds` | K: Ord | 等端点为空，反向拒绝。重叠输出原整段；间隙借树或窗口端点且截断到窗口。 | present | exported | experimental | SRC,RUN,MIRI,BORROW | ORDERED-RANGE | SAFE-RANGEMAP |
| rangemap.edit | `RangeMap::try_assign, try_erase, EditCause, EditError` | 写入: K: Ord + Clone；V: Clone，覆盖另需 Eq | 最后写入胜出，相接等值段合并。空或反向写拒绝。普通 Err 保留映射，交还原件；吐出 Err 不掩盖用户回调 panic。 | present | exported | experimental | SRC,RUN,MIRI | CORE-RECOVERY,COLL-UNWIND | SAFE-RANGEMAP |
| rangemap.cover | `RangeSet::try_cover, try_uncover` | K: Ord + Clone | 委托同一个事务内核；相邻覆盖归并。拒绝交还拥有的范围。 | present | exported | experimental | SRC,RUN | CORE-RECOVERY | SAFE-RANGEMAP |
| rangemap.absent | `闭区间、原地可变端点/值、Serde、可失败复制钩子、局部物理替换` | 全部 | 不长期借出可随意改写的逻辑内容，不承诺任意大小载荷在任意栈上运行。 | absent | not-exported | n/a | SRC | n/a | n/a |

本实现对应《allocx RangeMap：以起点查区间，以一次提交完成覆盖》。例如已有 `[0,10) → A`，
写入 `[3,7) → B` 后存储的是三个段；擦去 `[6,8)` 只会留下 `[0,3) → A, [3,6) → B, [8,10) → A`。
这时查询 `[4,9)`，重叠迭代产出原段 `[3,6)`、`[8,10)`，间隙只有 `[6,8)`。没有访问 6 或 7 的元素；
算法依赖端点比较，不做加一或减一。

## 编辑的语义与代价

段间可以留洞，不能重叠。完全相同的覆盖落在旧等值段中时不换代表；多个相接段归并则采用新值。
在表中改变排序键、等价关系或写出不一致的 Clone 属于逻辑错误，不可被树用作裸内存边界。
点查通过前驱找段；重叠查询把严格前驱和从窗口起点开始的有序范围拼接，至多两次树定位，
`O(log n + r)`，n 为存段数、r 为命中数，不涉及键值域的宽度。

孤立插入、无交集擦除、单段完整删除走普通有序树路径。拆段、归并或跨段改写从真实有序遍历得到物理排名，
先预留新树与退休缓冲，再一次提交，**一般写为 O(n)**；没有局部对数写承诺。暂存空间为旧树、
新树及 m 项退休槽，不能按删除后元素数估算峰值；授权范围之外的字节与节点尾隙不作新票。
只可能复制留下的端点及至多两份旧残片的值，不克隆整树。事务发布点和展开清理见
[安全说明](../safety/ordered.md#SAFE-RANGEMAP)。B+ 现有的[范围与小栈证据边界](../governance/open-issues.md)仍适用。

## 证据

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| SRC | `crates/allocx-rangemap/src/map.rs`；`crates/allocx-rangemap/src/set.rs`；`crates/allocx-btree/src/run.rs` | source-only | 源码 | n/a | f12eada7633bd891d3225a037900378ced299573 | unknown |
| RUN | `crates/allocx-rangemap/tests/range_edits.rs`；`crates/allocx-btree/tests/sorted_run.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-btree -p allocx-rangemap --test sorted_run --test range_edits` | f12eada7633bd891d3225a037900378ced299573 | pass |
| MIRI | `crates/allocx-rangemap/tests/range_edits.rs`；`crates/allocx-btree/tests/sorted_run.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-btree -p allocx-rangemap --test sorted_run --test range_edits` | f12eada7633bd891d3225a037900378ced299573 | pass |
| TARGET | `crates/allocx-rangemap/Cargo.toml`；`crates/allocx/src/lib.rs` | compile | thumbv6m-none-eabi | `cargo check --locked -p allocx-rangemap -p allocx --no-default-features --features allocx/rangemap --target thumbv6m-none-eabi` | f12eada7633bd891d3225a037900378ced299573 | pass |
| BORROW | `crates/allocx-rangemap/src/map.rs` | compile-fail | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-rangemap --doc` | f12eada7633bd891d3225a037900378ced299573 | pass |

## small 性能：事务边界的成本，而非通用局部写承诺

源码 `f12eada`，Ryzen 9 7950X / x86_64-unknown-linux-gnu，Rust 1.100.1，CPU 14；
3 种子各 8 对，10 ms 最低有效批次，17 格参考自对照与候选自对照均稳定。分母是 rangemap 1.9.0；
不是跨机器速度承诺。256 段轨迹中，无变化写仅用上游 20.2% 的时间，而热点小窗修改约用 72.5 倍，
256 B 值的小窗约 130.8 倍：**首版不适合频繁局部重写的长表**。不要把便宜的空操作与昂贵的实体重建平均。
后续如增加局部窗口预留，需先保住相同原件交还、旧树不被部分改写的契约，再按同轨复测。

| 用例 | allocx / 上游 | 95% 配对区间 | 控制与筛选 |
| --- | ---: | --- | --- |
| rangemap.equal-bridge | 32.500 | [32.459, 32.582] | stable, slow |
| rangemap.erase-all | 0.621 | [0.621, 0.622] | stable, pass |
| rangemap.fragment | 27.312 | [27.244, 27.335] | stable, slow |
| rangemap.gaps-long | 2.053 | [2.048, 2.059] | stable, slow |
| rangemap.gaps-short | 2.588 | [2.550, 2.596] | stable, slow |
| rangemap.hot-edit | 72.495 | [72.189, 73.042] | stable, slow |
| rangemap.long-key-hit | 0.631 | [0.627, 0.637] | stable, pass |
| rangemap.no-change | 0.202 | [0.202, 0.203] | stable, pass |
| rangemap.overlap-0 | 2.826 | [2.820, 2.874] | stable, slow |
| rangemap.overlap-1 | 2.555 | [2.522, 2.579] | stable, slow |
| rangemap.overlap-16 | 1.420 | [1.389, 1.429] | stable, slow |
| rangemap.overlap-all | 0.935 | [0.925, 0.947] | stable, pass |
| rangemap.point-end | 1.135 | [1.123, 1.150] | stable, slow |
| rangemap.point-hit | 1.067 | [1.053, 1.096] | stable, slow |
| rangemap.point-miss | 1.114 | [1.103, 1.116] | stable, slow |
| rangemap.sparse-insert | 0.758 | [0.758, 0.759] | stable, pass |
| rangemap.wide-hot | 130.837 | [130.589, 130.994] | stable, slow |

单独的空间轨：128 个原段中覆盖 50 个，保留一段左残片，78 个其他条目物理转移到新树；
新图 80 段，只调用 1 次用户值 Clone。旧请求 6,688 B，新请求 4,800 B，操作活请求峰值
13,088 B。这是带计数载荷的指定形状，不是 RSS。第二次分配的故障注入在三种种子下均拒绝并保留原输入及旧图。
配对的 1,632 条原始样本和 57 行正确性结果由[协议入口](../benchmarks/README.md)单独生成；本页不存放 CSV。
