# allocx-route：固定布局边界与带前缀回退

`no_std` 生产叶包，可直接依赖；默认无特性，生产仅依赖 `allocx-core`。门面 `route` 导出 `allocx::route`。清单未禁止发布，未据此确认发布或独立归档。下表以 `allocx_route` 为根；操作通过同名 Core trait 使用。

`ByLayout` 从请求重算端点；`Fallback` 则以实际交付者为准。两种构造都要求调用方证明[完整存储分离](../spec/routing.md#ROUTE-SEPARATION)。

## 接口与配置

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| GRANT01 | `ByLayout: Allocate + Release` | 两侧均实现 Release | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：按 R 而非 g 选侧，跨侧替换。带私有头的 Fallback 只发精确记录。 | present | exported | experimental | GRANT,GRANT-MIRI | ROUTE-LAYOUT | SAFE-ROUTE |
| R01 | `LayoutBounds::try_new / max_size / max_align` | 默认 | 尺寸零、对齐非法、合并上界无法形成布局分别为 LayoutBoundsError 的 ZeroSize、InvalidAlignment、UnsupportedLayout。 | present | exported | unspecified | Bounds | ROUTE-LAYOUT | SAFE-ROUTE |
| R02 | `ByLayout::new / bounds` | 默认；两端 Release | `const unsafe` 按值绑定两个端点。可读固定边界，不暴露可交换后端。 | present | exported | unspecified | Bounds,By,Manifest | ROUTE-SEPARATION,ROUTE-LAYOUT | SAFE-ROUTE |
| R03 | `ByLayout::try_allocate / release` | 默认 | 两上界同时满足选主端，否则选次端；失败不改道。归还以原请求重判，无前缀。 | present | exported | unspecified | By,Layout | ROUTE-LAYOUT,C5 | SAFE-ROUTE |
| R04 | `ByLayout::try_resize` | 默认 | 同路整份映射只交给所选端一次；跨路时申请、复制、归还，失败旧块不变。 | present | exported | unspecified | By,Layout | ROUTE-RESIZE | SAFE-ROUTE |
| R05 | `ByLayout::try_resize_in_place` | 两端 InPlaceResize | 同路转发；跨路先报 UnsupportedLayout，不触碰旧块。 | present | exported | unspecified | By,Layout | ROUTE-RESIZE | SAFE-ROUTE |
| R06 | `ByLayout::inspect` | 两端另有 Inspect | 依次记录 primary 和 secondary 子树。 | present | exported | unspecified | By | INSPECT-TREE | SAFE-ROUTE |
| R07 | `FallbackPolicy::new / default` | 默认 | 按序控制 Exhausted、UnsupportedLayout、QuotaExceeded、WouldBlock；默认仅前两项开启。 | present | exported | unspecified | Policy,Retry | ROUTE-RETRY | SAFE-ROUTE |
| R08 | `Fallback::new` | 两端 Release | `const unsafe` 绑定，保证覆盖带前缀的整块；两路各有配额不能推出共同上限。 | present | exported | unspecified | Owner,Policy | ROUTE-SEPARATION,ROUTE-CHARGES | SAFE-ROUTE |
| R09 | `Fallback::try_allocate` | 默认 | 先检查前缀与布局，无法表示不触及任一端。首败须全部类别获准才重试一次，双败保留先前摘要。成功先写实际归属再交付。 | present | exported | unspecified | Policy,Owner,Retry | ROUTE-RETRY,ROUTE-HEADER | SAFE-ROUTE |
| R10 | `Fallback::release` | 默认；unsafe 调用 | 由有效原载荷回读紧邻前缀，核偏移、还原原基址与请求；偏移或标记异常不猜测归还。 | present | exported | unspecified | Owner,Retry | ROUTE-HEADER,C5 | SAFE-ROUTE |
| R11 | `Fallback::try_resize` | 默认；unsafe 调用 | 使用外层复制辅助路径，可能换端。新旧前缀暂时并存，失败不消耗旧块。 | present | exported | unspecified | Owner,Retry | ROUTE-HEADER,ROUTE-CHARGES | SAFE-ROUTE |
| R12 | `Fallback::diagnostics / FallbackStats` | 默认，无需 Inspect | 首败重试按最终类别归入四项 retry 之一；次端恢复、次端失败各自记录。六项各有值与 `_saturated` 读取。本地 Cell 不提供 Sync。 | present | exported | unspecified | Counters,Retry | ROUTE-RETRY,INSPECT-VALUES | SAFE-ROUTE |
| R13 | `Fallback::inspect` | 两端另有 Inspect | 根及重试计数、两端子树；计数截断不替代节点截断。 | present | exported | unspecified | Tree,Retry | INSPECT-TREE,INSPECT-VALUES | SAFE-ROUTE |
| R14 | `Fallback: InPlaceResize / Trim；ByLayout: Trim` | 全部配置 | 没有回退原地能力，两路均不聚合 Trim。 | absent | not-exported | n/a | By,Owner,Tree | ROUTE-RESIZE,ROUTE-HEADER | n/a |

## 可复核证据

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| GRANT | `crates/allocx/tests/live_block_grant.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| GRANT-MIRI | `crates/allocx/tests/live_block_grant.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| Manifest | `crates/allocx-route/Cargo.toml:11-19`、`crates/allocx/src/lib.rs:58-59` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Bounds | `crates/allocx-route/src/lib.rs:17-35`、`crates/allocx-route/src/lib.rs:191-217` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| By | `crates/allocx-route/src/lib.rs:242-266`、`crates/allocx-route/src/lib.rs:367-464` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Policy | `crates/allocx-route/src/lib.rs:219-240`、`crates/allocx-route/src/lib.rs:268-333` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Owner | `crates/allocx-route/src/lib.rs:169-189`、`crates/allocx-route/src/lib.rs:353-364`、`crates/allocx-route/src/lib.rs:468-545` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Counters | `crates/allocx-route/src/lib.rs:45-167`、`crates/allocx-route/src/lib.rs:335-351` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Tree | `crates/allocx-route/src/lib.rs:547-616` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Layout | `crates/allocx-route/tests/route.rs:114` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-route --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Retry | `crates/allocx-route/tests/route.rs:157` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-route --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

该包实跑 1 个单元及 12 个集成用例。当前前缀含端点标记和偏移；后端大小为向上对齐后的头部跨度加客户大小，对齐取头和客户要求的较大值。它是私有内存布局，不是持久 ABI。若 `UnsupportedCoverage` 经投影成为可重试的布局错误，仍须另证备用路由受控，见[错误投影](../spec/budgets.md#BUDGET-ERROR)。

本页安全列如列出 `SAFE-ROUTE`，指[组件论证与缺口](../safety/routes.md#SAFE-ROUTE)，不是单项安全签收。
