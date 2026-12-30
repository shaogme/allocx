# allocx-sys：原始调用与上层证明分开

[清单](../../crates/allocx-sys/Cargo.toml) · [目标入口](../../crates/allocx-sys/src/lib.rs) · [工作区](../spec/workspace.md)

生产叶包；不依赖其他第三方或工作区包，没有构造器、全局分配器或通用 syscall 接口。默认无特性。模块需同时满足 feature 和目标条件；成功构建空包不代表能使用其中任何一种系统能力。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| SYS-VM | vm | feature = "vm"；已审查 64 位目标 | 对字节区间执行平台操作；零址映射须清理，失败不能伪称无资源。 | present | exported | experimental | SRC,VM-GNU,VM-MUSL,VM-MODEL | VM-PAGES | n/a |
| SYS-NUMA | numa | feature = "numa"；Linux x86_64/AArch64 LP64 | 系统调用失败、逐页负状态、合法节点 0 三者分明；不把查询当成放置许可。 | present | exported | experimental | SRC,NUMA-GNU,NUMA-GUEST | NUMA-OBSERVATION | n/a |
| SYS-WAIT | AddressWait | feature = "parking"；锁支持的 ABI | 一次同步等待或通知，不缓存借用地址。 | present | exported | experimental | SRC,LOCK-GNU | LOCK-WAITER | SAFE-LOCK |
| SYS-EXIT | ProcessExit | feature = "process"；同锁目标 | 终止当前进程，不允许回到 Rust 析构路径。 | present | exported | experimental | SRC,LOCK-GNU | LOCK-FATAL | SAFE-LOCK |
| SYS-TLS | TlsKey / TlsDestructor | feature = "tls"；pthread/FLS 和必要原子 | 使用匹配的 ABI。空结果与错误事实分开，不据此判断当前记录归谁。 | present | exported | experimental | SRC,TLS-WINE | TLS-EXIT | SAFE-TLS |
| SYS-CPU | cpu | feature = "cpu"；非 Miri 的已审查 x86_64 runtime 目标 | 固定叶、固定入口；只返回事实，不签发进程范围的指令资格。 | present | exported | experimental | SRC,CPU-MUSL,CPU-LTO | WS-TARGETS | SAFE-SIMD |
| SYS-BENCH | bench | feature = "bench"；Linux GNU/musl，子操作分别限制 ABI | 有界的系统测量原语，结果不等价于统计结论。 | present | exported | experimental | SRC,BENCH-GNU | WS-BENCH | n/a |

## 当前边界

x86_64 Linux GNU 与静态 musl 同机执行。QEMU AArch64 和 Wine 是仿真，不算原生平台。Windows GNU 产物由 MinGW 链接；用 rust-lld/COFF 导入库链接的最小 MSVC 目标程序亦非原生 MSVC SDK 或 native Windows 的等价物。Android 目标已类型检查，没有 Android 设备运行证据。非 LP64 的 x32/ILP32 不按架构名套用 mmap offset 和 Linux NUMA 系统调用号。裸 Linux 不能因内核名自动得到 glibc/pthread，Windows UWP 也不继承桌面 CPU/VM/FLS 的证明。

CPU 的“构建能力”和“本地读到的事实”均不自动扩大授权：GNU 2.31 可运行无 glibc 2.33 强符号的普通制品；显式 2.33 承诺要求对应 loader。musl 中只有资格返回值恰为 1 才执行本地 CPUID。Win32 探测恢复进入时的 LastError。静态 SIMD 与不支持 provider 的目标不链接 sys(cpu)。Hash 的固定宽度比较不探测；其既有的可选 Swiss 构造初始化与固定比较分开验证。

同一候选的三类运行证据不能互换：7950X 本机只有一个物理节点参与这次验证，不能测跨节点放置；双节点 NixOS QEMU 的 0→1、1→0 各 5 个冷租约全部观察到目标节点，guest 与控制器均正常退出，仅验证虚拟拓扑功能；未在原生多节点机器测延迟或带宽。工作区默认/全特性分别通过 1055/1408 项，CI 定义的 24 个 Miri 步骤共通过 735 项。AArch64 GNU/QEMU 与 Windows GNU/Wine 各完整跑过 28 条平台命令；不计作原生 AArch64 或 Windows 验收。

本页末表的 64 位十六进制 revision 是候选 sys 包内容的 SHA-256（按路径顺序，路径和内容各以 NUL 结束），不是尚未产生的合并提交。非 sys 的集成测试均针对同一候选工作树。

## 同机性能保护

在 7950X、Linux GNU、Rust 1.100.1 上，以改动前的 `3717802` 为 A，新版为 B。两程序均为独立 release fat-LTO consumer；线程固定 CPU 14（停车交接另用 CPU 15）。每格先做 A/A 再做 A/B 与 B/A，3 个种子、每种子 8 对；7 格共 672 个正式进程臂，最短 53.045 ms。七个 A/A 的配对区间均在 [0.95, 1.05]，包括校准在内共 756 个子进程正常退出。越低越好；只保护这些执行路径，不推断所有平台都提速。

| 操作 | A/A 中位 [95% 区间] | B/A 中位 | B/A 配对 95% 区间 |
| --- | --- | ---: | --- |
| 无争用加锁与解锁 | 0.99911 [0.99774, 1.00011] | 1.00029 | [0.99839, 1.00139] |
| 实际停车后的双线程唤醒交接 | 0.99872 [0.99466, 1.00357] | 1.00064 | [0.99753, 1.00748] |
| TLS 已有绑定 | 1.00003 [0.99991, 1.00016] | 1.00002 | [0.99903, 1.00018] |
| TLS 首次绑定 | 1.00760 [0.99313, 1.02215] | 0.96766 | [0.95331, 0.98478] |
| SIMD 已发布资格的热查询 | 0.99980 [0.99804, 1.00185] | 0.99229 | [0.98984, 0.99532] |
| 3 页 VM 批次：预留、提交、释放、回收 | 1.00122 [0.99199, 1.00479] | 0.99563 | [0.98794, 1.00137] |
| CPU affinity 往返 | 1.00058 [1.00020, 1.00241] | 0.99056 | [0.98919, 0.99195] |

计时用最终 release 消费者 ELF SHA-256 为 `5133b683fdeb3937ca4c2ae2d85c9968997b11901c099e007ba49b092f33b421`；早期候选的数字未混入上表。独立 `strace` 在基线和正式采样的最终制品上核对了等待与唤醒、VM、affinity 在相同操作数下的系统调用次数；不在计时进程内采集。16 次工作负载中，两个版本各有 16 次私有 futex WAIT 和 WAKE，VM 四类调用各 16 次，affinity 读 32 次、设 16 次。未把这些次数当作每个真实部署应用的开销。

## 如何审查新目标

先登记 OS/arch、指针宽度、目标 ABI、字节序及最低 libc/SDK；在相应平台模块说明 C 结构布局、原始错误和失败后所有权。再分列类型检查、目标链接、原生运行/模拟以及宿主是否实际允许该 syscall。没有对应权限、设备或 SDK 时不填作通过。不提供默认架构号，也不从 ISA 名称推断操作可用。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| SRC | crates/allocx-sys/src/lib.rs, crates/allocx-sys/Cargo.toml | source-only | 按声明目标 | n/a | b8942f1ce931be482b865c66181eed0be399e971b8710829e69a698497c87801 | unknown |
| VM-GNU | crates/allocx-vm/src/backend.rs | native | x86_64-unknown-linux-gnu | cargo test --locked -p allocx-vm --all-features | b8942f1ce931be482b865c66181eed0be399e971b8710829e69a698497c87801 | pass |
| VM-MUSL | crates/allocx-vm/src/backend.rs | native | x86_64-unknown-linux-musl，静态 ELF | cargo test --locked -p allocx-vm --all-features --target x86_64-unknown-linux-musl | b8942f1ce931be482b865c66181eed0be399e971b8710829e69a698497c87801 | pass |
| VM-MODEL | crates/allocx-vm/src/model.rs | miri | x86_64-unknown-linux-gnu | MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test -p allocx-vm --lib model:: | b8942f1ce931be482b865c66181eed0be399e971b8710829e69a698497c87801 | pass |
| NUMA-GNU | crates/allocx-sys/src/numa/linux.rs | native | x86_64-unknown-linux-gnu，节点 0；不证明跨节点放置 | cargo test --locked -p allocx-numa | b8942f1ce931be482b865c66181eed0be399e971b8710829e69a698497c87801 | pass |
| NUMA-GUEST | scripts/bench.py | emulated | 双虚拟节点 NixOS QEMU；双向各 5 份冷租约，10/10 观察到目标节点，不证明物理 NUMA 时延 | python3 scripts/bench.py numa-guest --out $OUT | b8942f1ce931be482b865c66181eed0be399e971b8710829e69a698497c87801 | pass |
| LOCK-GNU | crates/allocx-lock/src/parking.rs | native | x86_64-unknown-linux-gnu | cargo test --locked -p allocx-lock --all-features | b8942f1ce931be482b865c66181eed0be399e971b8710829e69a698497c87801 | pass |
| TLS-WINE | crates/allocx-tls/tests/local_key.rs | emulated | Windows GNU，Wine 11 | cargo test --locked -p allocx-tls --target x86_64-pc-windows-gnu | b8942f1ce931be482b865c66181eed0be399e971b8710829e69a698497c87801 | pass |
| CPU-MUSL | crates/allocx-simd/tests/platform_init.rs | native | x86_64-unknown-linux-musl，静态 ELF | cargo test -p allocx-simd --features runtime-dispatch --target x86_64-unknown-linux-musl | b8942f1ce931be482b865c66181eed0be399e971b8710829e69a698497c87801 | pass |
| CPU-LTO | scripts/check-sys-cpu.sh | compile | x86_64-unknown-linux-gnu，单线程已固定 CPU | scripts/check-sys-cpu.sh --qualified-host $QUALIFIED_CPU | b8942f1ce931be482b865c66181eed0be399e971b8710829e69a698497c87801 | pass |
| BENCH-GNU | crates/allocx-bench/src/lib.rs | native | x86_64-unknown-linux-gnu | cargo test -p allocx-bench --all-features | b8942f1ce931be482b865c66181eed0be399e971b8710829e69a698497c87801 | pass |
