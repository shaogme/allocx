# allocx-classes：固定表按布局选择端点

`no_std` 生产叶包，可直接依赖。默认无特性，仅依赖 `allocx-core`；门面用 `classes` 导出 `allocx::classes`。清单未禁止发布，不据此断言已发布或解包可用。下表从 `allocx_classes` 根查找；分配与归还方法来自 Core trait，`Allocate` 另有 Core 的 `Zeroed` blanket impl。

选路规则见[分类表](../spec/routing.md#ROUTE-CLASS)。例如大小相符、对齐不够时继续找表项；已选中的后端返回错误则停止。

## 接口与配置

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| C01 | `SizeClass / SizeClasses::try_new / ClassTableError` | 默认；A: Release + ?Sized，默认 dyn Release | `unsafe` 绑定表项和 large 的独占借用。逐项校验尺寸、对齐、严格字典序；失败报 InvalidSize、InvalidAlignment 或 UnsortedOrDuplicate，不发布路由。存储互斥须由构造者另证。 | present | exported | unspecified | Config,Select,Layout | ROUTE-SEPARATION,ROUTE-CLASS | SAFE-CLASSES |
| C02 | `SizeClasses::try_allocate` | 默认 | 按两项上限首个命中，未命中或空表选 large。原请求直传，错误不跨类重试。 | present | exported | unspecified | Select,Layout | ROUTE-CLASS | SAFE-CLASSES |
| C03 | `SizeClasses::release` | 默认；unsafe 调用 | 以当前请求重算原端点，转交原指针和完整请求，不以槽宽替代。 | present | exported | unspecified | Release,Layout | ROUTE-CLASS,C5 | SAFE-CLASSES |
| C04 | `SizeClasses::try_resize` | 默认；unsafe 调用 | 实现比较两端 `ptr::eq`，相等转发给旧后端，否则用外层复制辅助路径。普通跨类失败保留旧块；身份限制见下。 | present | exported | unspecified | Release,Move | ROUTE-RESIZE,C8 | SAFE-CLASSES |
| C05 | `InspectableRelease` | 默认；A: Release + Inspect | 重导 Core 组合能力；允许同一动态对象参与归还与观察，不要求静态表都走动态分派。 | present | exported | unspecified | Config | ROUTE-CLASS,INSPECT-TREE | SAFE-CLASSES |
| C06 | `SizeClasses::inspect` | 默认；A 还须 Inspect | 先写根，再按类索引与 large 写子树；节点不足时截断。 | present | exported | unspecified | Tree,Layout | INSPECT-TREE | SAFE-CLASSES |
| C07 | `SizeClasses: InPlaceResize / Trim` | 全部配置 | 无聚合原地或维护入口。不能据下层能力推断外层可以原地跨类调整。 | absent | not-exported | n/a | Release,Tree | ROUTE-RESIZE | n/a |

## 可复核证据

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| Config | `crates/allocx-classes/src/lib.rs:16-62`、`crates/allocx-classes/Cargo.toml:11-18`、`crates/allocx-core/src/capabilities.rs:13-15`、`crates/allocx/src/lib.rs:43-44` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Select | `crates/allocx-classes/src/lib.rs:64-115` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Release | `crates/allocx-classes/src/lib.rs:117-140` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Tree | `crates/allocx-classes/src/lib.rs:142-172` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Layout | `crates/allocx-classes/tests/classes.rs:466` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-classes --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Move | `crates/allocx-classes/tests/classes.rs:512` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-classes --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

实跑为该包 8 个集成用例。`ptr::eq` 是实现中的分支条件，不是对所有 `A` 的同域证明；尤其不能假设零尺寸句柄必有不同地址。这里没有证明任意后端在该分支下的身份，也没有复现错放。缺口不能靠已有搬迁用例消除。

本页安全列如列出 `SAFE-CLASSES`，指[组件论证与缺口](../safety/routes.md#SAFE-CLASSES)，不是单项安全签收。
