# `allocx-rangemap`：有限半开区间上的单值映射

直接使用 `allocx_rangemap::{RangeMap,RangeSet}`，或只打开门面的 `rangemap` 特性。
生产 `no_std`、禁止 unsafe，只经 Core 和默认 B+ 有序树申请显式分配域；不要求 A 可复制。
`rangemap = 1.9.0` 仅作开发比较。这里不提供任意重叠记录的 interval tree、闭区间、无界范围或全局容量查询。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| rangemap.serde | `RangeMapDeserializeSeed / RangeSetDeserializeSeed` | feature = "serde" | 本体写规范半开段；seed 拒绝交叠、反序、空段和未合并的相邻等值段，支持 non-Clone 端点。 | present | exported | unspecified | SERDE | COLL-ADAPTER | n/a |
| rangemap.new | `RangeMap/RangeSet::new_in, allocator, is_empty, segment_count, NewIn, AllocatorAware` | 基础 | 空构造不申请。段数不是覆盖点数，表不把节点余量作为可插段数。 | present | exported | experimental | SRC,RUN,TARGET | COLL-HANDLE,C5 | SAFE-RANGEMAP |
| rangemap.get | `RangeMap::value_at, segment_at, segments, SegmentRef; RangeSet::contains_point, ranges` | point: K: Ord | 已有段按起点升序；点命中须小于段尾。不复制端点或值。 | present | exported | experimental | SRC,RUN,MIRI | ORDERED-RANGE | SAFE-RANGEMAP |
| rangemap.window | `overlapping, intersects, gaps_within, Overlapping, Gaps, InvalidBounds` | K: Ord | 等端点为空，反向拒绝。重叠输出原整段；间隙借树或窗口端点且截断到窗口。 | present | exported | experimental | SRC,RUN,MIRI,BORROW | ORDERED-RANGE | SAFE-RANGEMAP |
| rangemap.edit | `RangeMap::try_assign, try_erase, EditCause, EditError` | 写入: K: Ord + Clone；V: Clone，覆盖另需 Eq | 最后写入胜出，相接等值段合并。空或反向写拒绝。普通 Err 保留映射，交还原件；吐出 Err 不掩盖用户回调 panic。 | present | exported | experimental | SRC,RUN,MIRI | CORE-RECOVERY,COLL-UNWIND | SAFE-RANGEMAP |
| rangemap.panic-edit | `RangeMap::assign_or_panic / erase_or_panic；RangeSet::cover_or_panic / uncover_or_panic` | panic-api, K: Ord + Clone；Map: V: Clone，assign 另需 Eq | 复用一次局部事务。空或反向写、比较顺序不一致、预留拒绝分别转 panic；普通拒绝保留原映射，不退回整树重建。 | present | exported | experimental | PAPI-ON,PAPI-RUN | COLL-ADAPTER,ORDERED-RANGE,CORE-RECOVERY,COLL-UNWIND | SAFE-RANGEMAP |
| rangemap.panic-additions-off | `RangeMap::assign_or_panic / erase_or_panic；RangeSet::cover_or_panic / uncover_or_panic` | 未启用 panic-api | try 写入仍返回拒绝原件，查询中的合法空窗口语义不变。 | present | not-exported | experimental | PAPI-OFF | COLL-ADAPTER | SAFE-RANGEMAP |
| rangemap.cover | `RangeSet::try_cover, try_uncover` | K: Ord + Clone | 委托同一个事务内核；相邻覆盖归并。拒绝交还拥有的范围。 | present | exported | experimental | SRC,RUN | CORE-RECOVERY | SAFE-RANGEMAP |
| rangemap.absent | `闭区间、原地可变端点/值、可失败复制钩子` | 全部 | 不长期借出可随意改写的逻辑内容，不承诺任意大小载荷在任意栈上运行。 | absent | not-exported | n/a | SRC | n/a | n/a |

本实现对应《allocx RangeMap：以起点查区间，以一次提交完成覆盖》。例如已有 `[0,10) → A`，
写入 `[3,7) → B` 后存储的是三个段；擦去 `[6,8)` 只会留下 `[0,3) → A, [3,6) → B, [8,10) → A`。
这时查询 `[4,9)`，重叠迭代产出原段 `[3,6)`、`[8,10)`，间隙只有 `[6,8)`。没有访问 6 或 7 的元素；
算法依赖端点比较，不做加一或减一。

## 编辑的语义与代价

段间可以留洞，不能重叠。完全相同的覆盖落在旧等值段中时不换代表；多个相接段归并则采用新值。
在表中改变排序键、等价关系或写出不一致的 Clone 属于逻辑错误，不可被树用作裸内存边界。
点查通过前驱找段；重叠查询把严格前驱和从窗口起点开始的有序范围拼接，至多两次树定位，
`O(log n + r)`，n 为存段数、r 为命中数，不涉及键值域的宽度。

前驱、窗口首尾和两条物理接缝定义待改的连续窗口，不再枚举全表取排名。
孤立插入不建事务窗；孤立插入和唯一条目删除沿已有 B+ 路径。同叶可保持合法占用时原地改写；
幸存 payload 不搬，普通小槽或无析构值不另申请。
否则只预留边界带的新节点；窗外整支子树原样转接，完整中段沿旧根退休。
固定扇出下保守成本为 O(树高² + 退休段数)，包括逐层定位分隔最小叶、窗口计数和销毁；
不按全树幸存项个数付移动成本。整表擦除立即换空根，但节点壳和用户析构仍须清理。
只复制必要端点及至多两份旧残片的值，不克隆整树。精确临时票、新旧节点都计入请求峰值；
拒绝还原活票和原值，不抹去诊断历史。见[安全说明](../safety/ordered.md#SAFE-RANGEMAP)。

## 证据

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 rangemap + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 rangemap，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-rangemap/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-rangemap --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| SRC | `crates/allocx-rangemap/src/map.rs`；`crates/allocx-rangemap/src/set.rs`；`crates/allocx-btree/src/plus/key_window.rs`；`crates/allocx-btree/src/plus/local_edit.rs` | source-only | 源码 | n/a | d4cba7614a5fc76cfbe26778a848b3f62124e0fe | unknown |
| RUN | `crates/allocx-rangemap/tests/range_edits.rs`；`crates/allocx-btree/tests/sorted_run.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-btree -p allocx-rangemap --test sorted_run --test range_edits` | d4cba7614a5fc76cfbe26778a848b3f62124e0fe | pass |
| MIRI | `crates/allocx-rangemap/tests/range_edits.rs`；`crates/allocx-btree/tests/sorted_run.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-btree -p allocx-rangemap --test sorted_run --test range_edits` | d4cba7614a5fc76cfbe26778a848b3f62124e0fe | pass |
| SERDE | `crates/allocx-rangemap/tests/serde_values.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-rangemap --features serde --test serde_values` | 08681ecaeb7c | pass |
| TARGET | `crates/allocx-rangemap/Cargo.toml`；`crates/allocx/src/lib.rs` | compile | thumbv6m-none-eabi | `cargo check --locked -p allocx-rangemap -p allocx --no-default-features --features allocx/rangemap --target thumbv6m-none-eabi` | f12eada7633bd891d3225a037900378ced299573 | pass |
| BORROW | `crates/allocx-rangemap/src/map.rs` | compile-fail | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-rangemap --doc` | f12eada7633bd891d3225a037900378ced299573 | pass |

## 历史 small 基线：整树重建版，不是现行局部路径的读数

源码 `f12eada`，Ryzen 9 7950X / x86_64-unknown-linux-gnu，Rust 1.100.1，CPU 14；
3 种子各 8 对，10 ms 最低有效批次，17 格参考自对照与候选自对照均稳定。分母是 rangemap 1.9.0；
不是跨机器速度承诺。256 段轨迹中，无变化写仅用上游 20.2% 的时间，而热点小窗修改约用 72.5 倍，
256 B 值的小窗约 130.8 倍：**首版不适合频繁局部重写的长表**。不要把便宜的空操作与昂贵的实体重建平均。
此表仅作历史对照；局部方案沿用同一计时轨，空间与失败协议升级为 rangemap-v2。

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
