# allocx-classes：固定表按布局选择端点

`no_std` 生产叶包，可直接依赖。默认无特性，仅依赖 `allocx-core`；门面用 `classes` 导出 `allocx::classes`。清单未禁止发布，不据此断言已发布或解包可用。下表从 `allocx_classes` 根查找；分配与归还方法来自 Core trait，`Allocate` 另有 Core 的 `Zeroed` blanket impl。

选路规则见[分类表](../spec/routing.md#ROUTE-CLASS)。例如大小相符、对齐不够时继续找表项；已选中的后端返回错误则停止。

## 接口与配置

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| GRANT01 | `SizeClasses: Allocate + Release` | A: Release | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：按精确请求选表项，相同编号才向下委托；跨项按原授权保留。 | present | exported | experimental | GRANT,GRANT-MIRI | ROUTE-CLASS,ROUTE-RESIZE | SAFE-CLASSES |
| C01 | `SizeClass / SizeClasses::try_new / ClassTableError` | 默认；A: Release + ?Sized，默认 dyn Release | `unsafe` 绑定表项和 large 的独占借用。逐项校验尺寸、对齐、严格字典序；失败报 InvalidSize、InvalidAlignment 或 UnsortedOrDuplicate，不发布路由。存储互斥须由构造者另证。 | present | exported | unspecified | Config,Select,Layout | ROUTE-SEPARATION,ROUTE-CLASS | SAFE-CLASSES |
| C02 | `SizeClasses::try_allocate` | 默认 | 按两项上限首个命中，未命中或空表选 large。原请求直传，错误不跨类重试。 | present | exported | unspecified | Select,Layout | ROUTE-CLASS | SAFE-CLASSES |
| C03 | `SizeClasses::release` | 默认；unsafe 调用 | 以当前请求重算原端点，转交原指针和完整请求，不以槽宽替代。 | present | exported | unspecified | Release,Layout | ROUTE-CLASS,C5 | SAFE-CLASSES |
| C04 | `SizeClasses::try_resize` | 默认；unsafe 调用 | 比较不可变表项编号或大块哨兵；相同才转发，否则外层搬迁。跨类失败保留旧块。 | present | exported | unspecified | ORDINARY | ROUTE-RESIZE,C8 | SAFE-CLASSES |
| C05 | `InspectableRelease` | 默认；A: Release + Inspect | 重导 Core 组合能力；允许同一动态对象参与归还与观察，不要求静态表都走动态分派。 | present | exported | unspecified | Config | ROUTE-CLASS,INSPECT-TREE | SAFE-CLASSES |
| C06 | `SizeClasses::inspect` | 默认；A 还须 Inspect | 先写根，再按类索引与 large 写子树；节点不足时截断。 | present | exported | unspecified | Tree,Layout | INSPECT-TREE | SAFE-CLASSES |
| C07 | `SizeClasses: InPlaceResize / Trim` | 全部配置 | 无聚合原地或维护入口。不能据下层能力推断外层可以原地跨类调整。 | absent | not-exported | n/a | Release,Tree | ROUTE-RESIZE | n/a |

## 可复核证据

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| GRANT | `crates/allocx/tests/live_block_grant.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| GRANT-MIRI | `crates/allocx/tests/live_block_grant.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| ORDINARY | `crates/allocx-classes/tests/classes.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-classes --all-features` | 45d479b73d98077020c9fc15f786caa680f1f0a5 | pass |
| Config | `crates/allocx-classes/src/lib.rs:16-62`、`crates/allocx-classes/Cargo.toml:11-18`、`crates/allocx-core/src/capabilities.rs:13-15`、`crates/allocx/src/lib.rs:43-44` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Select | `crates/allocx-classes/src/lib.rs:64-115` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Release | `crates/allocx-classes/src/lib.rs:117-140` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Tree | `crates/allocx-classes/src/lib.rs:142-172` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Layout | `crates/allocx-classes/tests/classes.rs:466` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-classes --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Move | `crates/allocx-classes/tests/classes.rs:512` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-classes --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

旧版用 `ptr::eq` 比较端点，无法排除零尺寸句柄共享地址。现在普通与授权路径均不依赖这个条件，见[选路实现](../../crates/allocx-classes/src/lib.rs)；旧证据保留用于对照。

本页安全列如列出 `SAFE-CLASSES`，指[组件论证与缺口](../safety/routes.md#SAFE-CLASSES)，不是单项安全签收。
