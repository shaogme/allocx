# allocx-simd：资格决定能否调用，策略决定是否调用

[清单](../../crates/allocx-simd/Cargo.toml) · [用法](../../crates/allocx-simd/README.md) · [安全论证](../safety/simd.md#SAFE-SIMD) · [基准](../benchmarks/README.md)

独立的 `no_std` 生产包，默认无特性，默认没有生产或构建依赖；已审查的 x86_64 目标在启用 runtime-dispatch 时依赖 allocx-sys(cpu)。门面没有重新导出 SIMD；Hash 的可选 `simd` 在首次成功的 Swiss 构造时尝试安全初始化；查找仍只使用静态定宽掩码。以下是实现状态，不是新增获批规范。工作区条款只约束依赖、打包与目标边界。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| SIMD01 | `U8x16 / U32x4 / Mask16 / Mask4` | 默认 | 数组转换、位运算、回绕加减、无符号比较、掩码首位、计数与选择；不承诺寄存器 ABI。 | present | exported | experimental | LANES,HOST,MIRI | WS-PRODUCTION | SAFE-SIMD |
| SIMD02 | `Block16::BACKEND / match1 / match2 / match3 / Needles3 / Masks3` | 默认 | 一至三个精确掩码，针值可重复；编译基线 SSE2、小端 AArch64 NEON 或便携。 | present | exported | experimental | LANES,HOST,ARM | WS-TARGETS | SAFE-SIMD |
| SIMD03 | `Engine::scalar / for_build / current` | 默认 | 不触发硬件探测；已有句柄保持不变。 | present | exported | experimental | ENGINE,THUMB,LINK,PKG | WS-PRODUCTION,WS-PACKAGE | SAFE-SIMD |
| SIMD04 | `Engine::initialize_auto / initialization_status / initialize_on_qualified_host / InitOutcome / InitStatus / InitError / HostProbe / InitSource / BuildOnlyReason` | 动态路径需 feature = "runtime-dispatch"；其他目标保留构建基线 | 安全入口允许只封存基线；unsafe 入口需宿主证明进程级前提；已封存不可升级、探测中不等待、失败不重试。 | present | exported | experimental | INIT-NATIVE,INIT-GLIBC,INIT-MUSL,INIT-WIN-BUILD,INIT-MIRI | WS-TARGETS | SAFE-SIMD |
| SIMD05 | `Engine::restrict / with_candidates / explain; Backend / Policy / Operation / Selection / Skipped / Mode / Reason / Unit` | 默认 | 策略不授予新资格。解释逻辑单位、组宽、可选自动门槛、余数、调用模式和首个被跳过的选项，不声称实际处理的元素数。 | present | exported | experimental | ENGINE,HOST,ARM,LEGACYCPU | WS-TARGETS | SAFE-SIMD |
| SIMD06 | `Engine::find_byte / count_byte / find_u32` | 默认 | 返回首个元素索引或精确命中数。F 支持字搜索，字节搜索和计数另需 BW。 | present | exported | experimental | HOST,ARM,ASAN | WS-TARGETS | SAFE-SIMD |
| SIMD07 | `Engine::bytes_equal / xor_into / LengthMismatch` | 默认 | 等值可早退，异长异或不写。F 支持异或，不依赖 BW；字节比较使用 AVX-512 时另需 BW。 | present | exported | experimental | HOST,ARM,ASAN | WS-TARGETS | SAFE-SIMD |
| SIMD08 | `Engine::bind_find / bind_count / bind_equal / bind_find_u32 / bind_xor; FindByte / CountByte / EqualBytes / FindU32 / XorInto / Unavailable` | 默认 | 仅能绑定当前操作已有资格的实现；run 和 explain 对不足整组的输入均走便携逻辑。 | present | exported | experimental | ENGINE,HOST,ARM,LEGACYCPU | WS-TARGETS | SAFE-SIMD |
| SIMD09 | `Capabilities::{scalar,for_build,current,initialize_auto,supports,restrict} / KernelClass` | 默认；已有的 runtime-dispatch 能力只取终态的一次性发布 | 构建基线外只授予证据完备的 Rust 指令闭包；F、DQ、BW、x86 AES 分别核对。Win32 受限汇编不等于通用 Rust 资格。没有公开的位构造、合并或函数注册入口。 | present | exported | experimental | CAPS-NATIVE,CAPS-GLIBC,CAPS-MIRI,CAPS-CROSS | WS-TARGETS | SAFE-SIMD |

## 证据与适用范围

自动路径的窄基线保持原门槛。首块优先和多块搜索、分流计数、成对比较和交错写入是显式候选；没有把实验结果写成跨机器保证。SSE2、NEON 在普通快照和候选快照上的绑定也区分两版内核。绑定继承当前许可；收窄另一个快照不会撤销它。

下面使用提交 ef8e51c 的历史证据，不能替代新版初始化的对应验收。Rust 1.100.1，x86_64 Linux 主机。默认和显式初始化分开验证。CPU 可用的 SSE2、AVX2、F、BW 绑定实际运行，16 道掩码穷举 65,536 种，长度 0…257、错位、四路计数 255 次前后、跨块命中、长段和页边界另有差分。NEON 和缺少 AVX 的 x86 环境是 QEMU 功能验证，不是原生性能证据。Windows、i686 只验证构建；Android、musl 与原生 AArch64 本轮没有实测。Miri 与 ASan 使用 nightly 995a63205。归档排除基准且不需要工作区开发依赖；源码目录本身仍继承工作区字段。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| LANES | crates/allocx-simd/src/lanes.rs | source-only | 所有目标 | n/a | ef8e51cee8eefc255afd6e9d595c24ab887be6c6 | unknown |
| ENGINE | crates/allocx-simd/src/engine.rs | source-only | 所有目标 | n/a | ef8e51cee8eefc255afd6e9d595c24ab887be6c6 | unknown |
| INIT | crates/allocx-simd/src/detect.rs、crates/allocx-simd/src/detect/publication.rs | source-only | x86_64 | n/a | ef8e51cee8eefc255afd6e9d595c24ab887be6c6 | unknown |
| HOST | crates/allocx-simd/tests/contracts.rs、crates/allocx-simd/tests/protected.rs | native | x86_64-unknown-linux-gnu | `cargo test -p allocx-simd --all-features --release` | ef8e51cee8eefc255afd6e9d595c24ab887be6c6 | pass |
| ARM | crates/allocx-simd/src/neon.rs | emulated | aarch64-unknown-linux-gnu，QEMU | `cargo test -p allocx-simd --target aarch64-unknown-linux-gnu --all-features --release --lib --tests`，配置仓库 QEMU runner | ef8e51cee8eefc255afd6e9d595c24ab887be6c6 | pass |
| LEGACYCPU | crates/allocx-simd/tests/contracts.rs | emulated | x86_64-unknown-linux-gnu，QEMU Nehalem | `cargo test --release -p allocx-simd --target x86_64-unknown-linux-gnu --all-features --lib --test contracts`，runner 选择 `qemu-x86_64 -cpu Nehalem` | ef8e51cee8eefc255afd6e9d595c24ab887be6c6 | pass |
| THUMB | crates/allocx-simd/src/detect.rs | compile | thumbv6m-none-eabi | `cargo check -p allocx-simd --target thumbv6m-none-eabi --all-features` | ef8e51cee8eefc255afd6e9d595c24ab887be6c6 | pass |
| WIN | crates/allocx-simd/src/detect.rs | compile | x86_64-pc-windows-msvc、x86_64-pc-windows-gnu、i686-pc-windows-msvc、i686-unknown-linux-gnu | 各自 `cargo check -p allocx-simd --all-features --target TARGET` | ef8e51cee8eefc255afd6e9d595c24ab887be6c6 | pass |
| LINK | tests/no-alloc-link/src/main.rs | compile | x86_64-unknown-linux-gnu | `sh scripts/check-no-alloc-link.sh`，三种配置均保活计数路径 | ef8e51cee8eefc255afd6e9d595c24ab887be6c6 | pass |
| PKG | crates/allocx-simd/Cargo.toml | packaged | x86_64-unknown-linux-gnu | `cargo package -p allocx-simd --locked --offline`，工作区外解包后默认和全特性离线测试 | ef8e51cee8eefc255afd6e9d595c24ab887be6c6 | pass |
| MIRI | crates/allocx-simd/tests/contracts.rs | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test -p allocx-simd --all-features`，便携子集 | ef8e51cee8eefc255afd6e9d595c24ab887be6c6 | pass |
| ASAN | crates/allocx-simd/tests/protected.rs | native | x86_64-unknown-linux-gnu | `RUSTFLAGS=-Zsanitizer=address cargo +nightly test --target x86_64-unknown-linux-gnu -p allocx-simd --all-features --release --lib --tests` | ef8e51cee8eefc255afd6e9d595c24ab887be6c6 | pass |
| INIT-NATIVE | crates/allocx-simd/tests/platform_init.rs、crates/allocx-hash/tests/simd_initialization.rs | native | x86_64-unknown-linux-gnu | `cargo test --offline --locked --workspace --all-features --release`，seccomp 在 exec 前安装，另测 fork/竞争/失败 | f4c0397e45e3088a3344b0fef2d2b4b34ff91531 | pass |
| INIT-GLIBC | crates/allocx-simd/tests/platform_init.rs | native | x86_64-unknown-linux-gnu，glibc 2.44 | `RUSTFLAGS="--cfg allocx_glibc_2_33" cargo test --locked -p allocx-simd --features runtime-dispatch --release`，独立进程覆盖三种 tunable | f4c0397e45e3088a3344b0fef2d2b4b34ff91531 | pass |
| INIT-MUSL | crates/allocx-simd/tests/platform_init.rs、crates/allocx-simd/tests/protected.rs | native | x86_64-unknown-linux-musl，静态 Rust 自含 CRT | `cargo test --locked --release --target x86_64-unknown-linux-musl -p allocx-simd -p allocx-hash --features allocx-simd/runtime-dispatch,allocx-hash/simd,allocx-hash/tpht-chained` | f4c0397e45e3088a3344b0fef2d2b4b34ff91531 | pass |
| INIT-WIN-BUILD | crates/allocx-simd/src/detect/platform/windows.rs、crates/allocx-simd/src/win_kernels.rs | compile | x86_64-pc-windows-gnu 与 x86_64-pc-windows-msvc | 两个 target 的 `cargo clippy --locked -p allocx-simd --all-targets --all-features -- -D warnings`；GNU PE 已链接并检查导入，MSVC 发出目标文件；不是原生执行 | f4c0397e45e3088a3344b0fef2d2b4b34ff91531 | pass |
| INIT-MIRI | crates/allocx-simd/tests/contracts.rs、crates/allocx-hash/tests/boundaries.rs、crates/allocx-hash/tests/ownership.rs | miri | x86_64-unknown-linux-gnu | `cargo +nightly miri test -p allocx-simd --all-features --lib --test contracts`，Hash 同样以严格出处运行 lib/boundaries/ownership | f4c0397e45e3088a3344b0fef2d2b4b34ff91531 | pass |
| INIT-ARM-QEMU | crates/allocx-simd/tests/contracts.rs、crates/allocx-simd/tests/protected.rs | emulated | aarch64-unknown-linux-gnu，QEMU | `cargo test --locked --release --target aarch64-unknown-linux-gnu -p allocx-simd --features runtime-dispatch --lib --test contracts --test protected`；仅静态 NEON 行 | f4c0397e45e3088a3344b0fef2d2b4b34ff91531 | pass |
| INIT-ANDROID | crates/allocx-simd/src/engine.rs | compile | aarch64、armv7、x86_64、i686 Android | 按 ABI 分别 `cargo check --locked --target TARGET -p allocx-simd -p allocx-hash --features allocx-hash/simd`；不是 NDK 链接或设备运行 | f4c0397e45e3088a3344b0fef2d2b4b34ff91531 | pass |
| CAPS-NATIVE | crates/allocx-simd/src/detect/publication.rs、crates/allocx-simd/tests/contracts.rs | native | x86_64-unknown-linux-gnu，7950X | `cargo test --offline --locked --release --all-features -p allocx-simd`：旧内核绑定及原生资格对照、非法编码、独立特性组合、保护页 | 522a86e8239c8dd809b77db901b5d10972df9250d917a5b7d611e56de7444960 | pass |
| CAPS-GLIBC | crates/allocx-simd/src/detect/platform/glibc.rs、crates/allocx-simd/tests/platform_init.rs | native | x86_64-unknown-linux-gnu，动态 glibc | `RUSTFLAGS="--cfg allocx_glibc_2_33" cargo test --offline --locked --all-features -p allocx-simd --lib --test platform_init`：新进程禁用 AVX2/F/BW/DQ；AES 的缺席/禁用以独立 present/active 组合单测覆盖，不假设加载器实现 -AES tunable | 522a86e8239c8dd809b77db901b5d10972df9250d917a5b7d611e56de7444960 | pass |
| CAPS-MIRI | crates/allocx-simd/src/detect/publication.rs | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --offline --locked --all-features -p allocx-simd --lib`；合成状态不执行硬件叶 | 522a86e8239c8dd809b77db901b5d10972df9250d917a5b7d611e56de7444960 | pass |
| CAPS-CROSS | crates/allocx-simd/src/capabilities.rs、crates/allocx-simd/src/detect.rs | compile | thumbv6m-none-eabi、i686 GNU、AArch64/ARMv7/x86_64 Android、x86_64 musl、Windows GNU/MSVC | `cargo check --offline --locked --all-features -p allocx-simd --target TARGET`；目标检查不是 Windows 或 Android 原生验收 | 522a86e8239c8dd809b77db901b5d10972df9250d917a5b7d611e56de7444960 | pass |

CAPS 行的 revision 为源码内容摘要：在仓库根对 `crates/allocx-simd/src` 和 `crates/allocx-simd/tests` 内所有 `*.rs` 文件按相对路径的字节序排序，逐行输出 `sha256sum`，再对全部行求 SHA-256。合成闭包用例覆盖真实机器上不一定存在的组合；不能据此断言在该组合的实体机器上运行过。

新版证据中，GNU 的通用入口与专用构建中的安全入口都保留构建基线。专用宿主选择 glibc 快照才扩充资格；测试不把 loader 当前核快照当作跨 CPU 保证。通用 no-CRT 动态夹具另在 Debian glibc 2.31 加载器运行，不依赖 `GLIBC_2.33` 符号；这是定向兼容证据，不承诺完整工作区的 Rust 运行时可在所有旧 glibc 上启动。

Windows 宽叶没有原生验收。GNU PE 的新查询入口未成为强导入，Wine 未完成启动，MSVC 只发出目标文件。AVX2、F 的自动资格仍分别受平台和状态门限制；F 不授权 BW。原生 Windows 的 F 无 BW、处理器组/迁移、WOW/ARM64 仿真和可选 XState 仍须补验。ARM/Android 也不把模拟或交叉检查算作设备验收。
