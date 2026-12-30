# allocx-interop：显式 Rust allocator 桥

[包清单](../../crates/allocx-interop/Cargo.toml) · [AX-1006 提案](../decisions/AX-1006-allocator-interop.md) · [安全论证](../safety/interop.md#SAFE-INTEROP)

面向 Rust 1.100.1 稳定工具链；普通标准 Allocator 在 1.100.0 已稳定。生产包 `#![no_std]`，默认特性为空，正常依赖仅 `allocx-core`；`allocx/interop` 可选重导出。没有默认分配器；候选实现未签收，不保证已发布。工作区集成测试及其仅路径 dev 依赖不进入发布归档。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| in-ax | `FromAllocator::allocate_only / with_release` | Rust Allocator；Release 需 C6 认证 | 普通/零分别调用所选实例的对应入口，按实际返回长度和 ceiling 发放、精确请求归还；默认映射复制改容。 | present | exported | experimental | INPUT,NATIVE,ZERO26 | CORE-CAPABILITY,C6,CORE-RESIZE | SAFE-INTEROP |
| in-ga | `FromGlobalAlloc::allocate_only / with_release` | 明确静态实例；Release 需 C6 认证 | 只发 exact；同一实例 alloc/alloc_zeroed 签发、dealloc 归还；不等价于全局函数。 | present | exported | experimental | INPUT,NATIVE,ZERO26 | C1,C5,C6 | SAFE-INTEROP |
| out | `StdOps / LocalStdBridge / StdView` | 完整端点不展开；局部固定槽 | exact 或 bounded；保原票、接收 fitting、成功复用原槽；零签发直调端点，grow_zeroed 单独清旧 fitting 之后的授权后缀；普通失败保旧，按 layout 处理零。 | present | exported | experimental | OUTPUT,TICKETS,NATIVE,MIRI,CROSS,EMU,ZERO26 | CORE-RESIZE,C4,C5,C8,DOMAIN-ENDPOINT | SAFE-INTEROP |
| noheap | `allocx::interop` | 显式 feature | 原类型重导出；不增加 heap、std、alloc 正常边。 | present | exported | experimental | MANIFEST,LINK,ARCHIVE | WS-FACADE,WS-PRODUCTION | SAFE-INTEROP |
| future | 全局注册、共享、无表恢复、原生前缀 resize | 无 | 不提供；局部试验、域正确性不延伸到这些能力。 | absent | not-exported | n/a | OUTPUT | n/a | SAFE-INTEROP |

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| ZERO26 | `crates/allocx-interop/tests/interop.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked --target x86_64-unknown-linux-gnu -p allocx-interop --test interop` | 5079fcafd91195c272db3e84e6ae471d43de6c82 | pass |
| INPUT | crates/allocx-interop/src/import.rs | source-only | Core | n/a | ebd0e3bf6be6bf88fe8703d2bf87151f9ebc659f | unknown |
| OUTPUT | crates/allocx-interop/src/export.rs | source-only | Core | n/a | ebd0e3bf6be6bf88fe8703d2bf87151f9ebc659f | unknown |
| TICKETS | crates/allocx-interop/src/tickets.rs | source-only | Core | n/a | ebd0e3bf6be6bf88fe8703d2bf87151f9ebc659f | unknown |
| MANIFEST | crates/allocx/Cargo.toml | source-only | features | n/a | ebd0e3bf6be6bf88fe8703d2bf87151f9ebc659f | unknown |
| NATIVE | crates/allocx-interop/tests/interop.rs | native | x86_64 Linux / 1.100.1 | cargo test --locked -p allocx-interop | ebd0e3bf6be6bf88fe8703d2bf87151f9ebc659f | pass |
| MIRI | crates/allocx-interop/tests/interop.rs | miri | x86_64 Linux / nightly 995a63205 | MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-interop --test interop | ebd0e3bf6be6bf88fe8703d2bf87151f9ebc659f | pass |
| CROSS | crates/allocx-interop/src/lib.rs | compile | Thumbv6m、Thumbv7em、i686 Linux、x86_64 Windows GNU/MSVC、AArch64 Linux | cargo check --locked --no-default-features -p allocx-interop -p allocx --features allocx/interop --target <triple> | ebd0e3bf6be6bf88fe8703d2bf87151f9ebc659f | pass |
| LINK | tests/no-alloc-link/src/main.rs | compile | x86_64 Linux；默认、panic-api、inspect-ext | sh scripts/check-no-alloc-link.sh | ebd0e3bf6be6bf88fe8703d2bf87151f9ebc659f | pass |
| EMU | crates/allocx-interop/tests/interop.rs | emulated | AArch64 Linux / QEMU user mode，1.100.1 | cargo test --locked --target aarch64-unknown-linux-gnu -p allocx-interop --test interop | ebd0e3bf6be6bf88fe8703d2bf87151f9ebc659f | pass |
| ARCHIVE | crates/allocx-interop/Cargo.toml | packaged | x86_64 Linux / 1.100.1；本地离线 | cargo package -p allocx-core -p allocx-interop --locked --offline | ebd0e3bf6be6bf88fe8703d2bf87151f9ebc659f | pass |

实测证据绑定测试生产提交和具体工具链；源码定位本身不代表实测、全平台或性能结果。交叉检查和 QEMU 不代替 Windows、Thumb 或 AArch64 的原生运行。归档经过离线解包构建及外部消费者验证，未上传 registry。

本次零签发与 fitting 改容仍可在 AArch64 验证：同一生产提交的互操作测试在 QEMU user-mode 下通过 11 项。使用目标产物已指定的动态加载器与运行库，不把模拟视为原生运行。
