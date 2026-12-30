# SIMD：切片边界、指令资格和一次发布

[系统边界](../status/allocx-sys.md)提供受限的本地观察或平台事实，没有 Grant 构造器。运行时资格和 fork 后的已发布状态都由 SIMD 决定。

<a id="SAFE-SIMD"></a>
## 哪些字节可以访问

接口只接受已初始化的数组和切片。两个输入都只读时允许别名；异或的目标按 Rust 可变借用规则独占，不能与源重叠。两端长度不符时，比较返回 false，异或在首次写入前返回错误。库不读取容量、填充、前后邻接分配或 MMIO，不提供原始指针入口。查找与比较允许早退，不是恒时操作。

[定宽路径](../../crates/allocx-simd/src/lanes.rs)只读一组 16 字节。三个 needle 分别产生一个低位对应低索引的掩码，即使值重复也不合并。掩码取反只改变有效位。[x86](../../crates/allocx-simd/src/x86.rs) 和 [NEON](../../crates/allocx-simd/src/neon.rs) 以安全切分得到完整数组和余数，在完整组内从原切片派生指针做非对齐载入，余数只走便携循环。不向下对齐、不跨页试读、不靠重叠最后一组补尾。异或读写用同一目标指针，每个元素恰好更新一次。

[Block16](../../crates/allocx-simd/src/lanes.rs) 的每一个输出掩码都必须精确：对每个针值，位 i 为 1 当且仅当数组第 i 字节与它相等，包括重复的针。标量逐项置位；SSE2 的逐字节相等比较产生 0xff 或 0，movemask 按地址从低到高提取最高位到 bit 0…15；小端 NEON 分成两个八道半组分别按 1…128 加权求和，每半最多 255。编译期选择不依赖进程状态。[Swiss](hash.md#SAFE-HASH) 据此判断控制组中哪些槽可读、哪些可写；改动不允许放宽为近似匹配。

切片搜索的多块 OR 只判定能否跳过批次；若可能命中，先按**块序**再按道序取首项。仅对非零结果取最低置位。SSE2/AVX2 的 dword 比较可提取每项四个相同位再除以 4，或直接提取每个 dword 的符号位；F 直接取每项的一位。小端 NEON 的字节搜索候选可把每个真道压成四位，最低位索引除以 4；这不是完整掩码接口。组基址和计数在输入元素数内，不用未检查的字节长度乘法决定是否能载入。

候选计数每组使用四路独立累加器，每条 8 位道至多累加 255 次，再分别扩大后求和；不能在扩大前合并。之后处理剩余整组和尾部。比较的多块归并要求每一对都相等，不可用能相互抵消的异或和。F 的 XOR 只对完整的 64 字节块执行；与窄版一样，绝不为尾部读入相邻页。

## 谁证明这条指令能执行

[计划表](../../crates/allocx-simd/src/engine.rs)按操作持有私有、签名匹配的函数指针。公开的后端名只是绑定请求，不是执行凭据。构建基线来自目标特性；运行时扩充只能来自下述探测。限制只能收窄已有资格，启用候选只能在合格项中挑选。库自己的操作由私有 Profile 选表；跨 crate 使用下述独立资格快照，不能由表名反推 ISA。各操作条目的宽度是最小执行粒度，自动门槛另存且不小于宽度，未晋级项没有门槛。候选或绑定只能绕过性能门槛，不能绕过资格或最小执行粒度。`ScalarOnly` 只留便携项，`NoAvx512` 同时排除 F、BW、DQ；多次限制取交集，不撤销旧绑定，也不影响定宽掩码。完整循环只在入口选择一次；对不够宽的输入，绑定与自动入口均使用便携操作。`explain` 说明所选主循环，不保证早停后处理过全部输入。

创建快照时逐行核对：只有当所有窄基线门槛都等于组宽、所有更宽条目均未晋级时，才可省略每次调用的门槛扫描。无硬件资格的行把便携条目本身用作基线；短输入仍取便携条目。任一操作有不同门槛时，全部自动调用使用完整选择逻辑；候选路径只从原有合格行选取。执行和解释共用同一个选择函数。

- x86 与 x86_64 可用静态 SSE2；高阶核限 x86_64。小端 AArch64 只按静态 NEON 和独立的 AES 承诺；没有 ARM32 NEON 叶。Android、非列明目标、Miri 和缺 32 位原子的构建不做动态探测。构建时提高整程序 ISA 下限后，选择 Scalar 也不能撤回。
- [Win32](../../crates/allocx-sys/src/cpu/windows.rs) 用原生 AMD64 检查与系统 PF_AVX/PF_AVX2、已启用的 0x06 取证，不读取 CPUID。受限整数 AVX2 叶不继承 Rust AVX2 的额外特性；SSE2 基线和尾部仍按构建承诺编译。受限 F 只有 u32 和 XOR，另需 PF_AVX512F + 0xe6 **全线程**。当前只在可辨认的、可选 XState 出现前的 Windows 10 19041…19045 授予 F；未知范围收窄，F 不授权 BW。不调用启用可选状态的 API。晚绑定从已载入系统模块取公开可选符号，不按路径加载 DLL，保持 LastError。[受限叶](../../crates/allocx-simd/src/win_kernels.rs)显式写完整块操作，声明寄存器别名的破坏，计数和尾部按构建指令集编译。
- generic GNU 的安全入口不读加载器、不使用 CPUID。专用 GNU LP64 动态 glibc 2.33+ 构建才编译[公共快照适配](../../crates/allocx-sys/src/cpu/local.rs)，只由宿主显式选择；取 active/usable 与 present 交集，再按叶的闭包验证，不能靠 F、BW 或 AVX2 的单一位推断其他值。通用产物不导入该符号、不引 libdl。静态或无 CRT 不借用这份快照；已读表也不替宿主保证未来 CPU。
- [受控 CPUID](../../crates/allocx-simd/src/detect/platform.rs) 在 musl 上只在原始 `ARCH_GET_CPUID` 返回恰好 1 时继续；不改 libc errno，不在自动路径发系统调用，不装 `.init_array`。seccomp 可令系统调用不返回，允许其运行而不被拦杀、保证请求不伪造成功，是进入者的先验义务。启用或禁止 CPUID 是当前线程的许可，不是所有未来 CPU 已获 SIMD 资格的证明。
- [分类器](../../crates/allocx-simd/src/detect/publication.rs)先查基本叶上限、FXSR/SSE/SSE2；更高的 Rust 内核要求 SSE3、SSSE3、SSE4.1/4.2、POPCNT、XSAVE/OSXSAVE/AVX 以及叶 7 的 AVX2。至此才读取 XCR0；YMM 要 0x06，F 要 FMA/F16C/F 和 0xe6，字节 AVX-512 叶另查 BW。DQ 另查叶 7.EBX[17]，与 BW 互不蕴含。AES-XMM 单独查叶 1.ECX[25]，需 XMM 基线，不要求 YMM 或 ZMM；绝不借此授权 VAES、SSSE3、VL、BMI 或 VPOPCNTDQ。GNU active 位已经反映加载器的状态门，不假造 XCR0 数值。

`unsafe initialize_on_qualified_host` 唯一允许宿主扩大 CPU 范围承诺的入口。所选 provider 必须可合法访问且可信；调用方必须证明程序执行发布的任何入口的整个时期，所有线程和 CPU 均持续具备相关指令和 OS 状态，涵盖亲和性扩张、热插拔、VM 迁移、fork。仅测一核不够。禁用 CPUID、SIGSYS 或强杀不能由 Result 或析构守卫修复。通用程序可直接 `initialize_auto`，其 BuildOnly 不是错误。两类入口共用一个缓存，Hash 打开现有 `simd` 时在首次成功 Swiss 构造中尝试安全入口。

[只读资格快照](../../crates/allocx-simd/src/capabilities.rs)以构建承诺为下限，只接纳同一次发布中有证据的完整 Rust 叶。`Sse2`、`Avx2`、`Avx512F` 与 `Avx512FAndDq/Bw` 是不同类别。Win32 受限汇编资格不授予任何额外的通用 Rust 叶；ARM AES 与 x86 AES-XMM 也不是同一类别。公开 API 不接受原始整数、指针或任意特性表。调用方在构造操作句柄时检查其全部依赖，不应在每个键的热路径重新检测。快照是否支持某叶不决定采用该叶的长度阈值。

## 谁可以发布

[缓存](../../crates/allocx-simd/src/detect/publication.rs)的单个 32 位原子字只表示有限状态，不从整数构造指针。每份已链接的库静态状态至多尝试一次真实探测。强 CAS 以 AcqRel 把 Cold 改为 Probing，失败以 Acquire 观察状态。仅胜者调用所选 provider；成功以 Release 发布完整的（来源、静态表、独立的 AES/DQ 证据）记录，不具备范围时封存 BuildOnly，探测失败或展开永久置 Failed。没有重设入口。

初始化竞争者遇到 Probing 返回 Busy，重入不等待。普通读者只做一次 Acquire，遇到未就绪、失败或未知状态即用构建基线。已取句柄不刷新。fork 不重置缓存。子进程继承 Cold 仍可在满足前提后发起探测；继承 Ready 时必须延续相同的 CPU 和 OS 状态承诺，继承 BuildOnly 或 Failed 不重试。已封存后显式请求不会升级。若胜者永久暂停，或 fork 继承了 Probing，`current` 仍可取构建基线，探测则可能永久 Busy。这不是 fork 后任意操作均异步信号安全的承诺。测试用私有缓存与合成位组合，不产生可执行的伪造句柄。没有异步强杀或非法指令恢复保证。

[证据及缺口](../status/allocx-simd.md)区分原生、模拟、交叉编译与解释器。保护页不能覆盖所有对齐和平台；Miri 不执行硬件专用叶；基准结果不证明安全。
