# allocx-bench：开发工具，不是生产后端

[测量协议](../benchmarks/README.md) · [工作区边界](../spec/workspace.md#WS-BENCH) · [清单](../../crates/allocx-bench/Cargo.toml) · [Rust 入口](../../crates/allocx-bench/src/lib.rs)

`publish=false`，不属于 default-members，`autobenches=false`，默认 feature 为空。
仅在仓库开发侧通过路径依赖，使用宿主 std，不是 `allocx` 门面的模块。生产包只在
dev-dependencies 使用此工具；普通依赖仅可选的 Core。`list` 从清单发现 23 个业务包、
33 个 bench 目标、55 个运行登记；另有本包的一个合成 fixture，不计入上述数字。
这不是目标都已实跑的声明。单独的打包探针也不代表任何生产包已发布。

## Rust 调用

路径相对于 `allocx_bench::`。`config`、`harness`、`trees` 私有，公共类型从包根导出。
`safety=n/a` 表示此表没有另立生产协议；工具自身的 FFI 与宿主分配前提见表下。
错误若未另指，按 `std::io::Result` 报告。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| package | `allocx-bench` | 开发路径依赖 | 不进入生产依赖图；禁止发布，基准目录不作为业务包依赖 | present | not-exported | n/a | manifest,deps | WS-PACKAGE | SAFE-BENCH |
| stage | `Stage::name` | 默认 | identity、plan、verify 和七类业务轨道的协议名 | present | exported | unspecified | config,tests | WS-BENCH | SAFE-BENCH |
| parse | `BenchConfig::parse` | 默认 | 无参或首参 --help 为 Ok(None)，不代表完成。重复、未知或无效项报错；内部 --seeds 不是驱动的 --seed | present | exported | unspecified | config,tests | WS-BENCH | SAFE-BENCH |
| inputs | `BenchConfig::inputs → &RunInputs` | 默认 | 借用配置持有的路径、种子、CPU、阶段、计时下限和参数；套件还要校验组合 | present | exported | unspecified | config,tests | WS-BENCH | SAFE-BENCH |
| work | `Comparison、Workload、Datum` | 默认 | 绝对量或具名配对；借用标签，按一条逻辑轨迹给单位和摘要，非整批计数 | present | exported | unspecified | records,fixture | WS-BENCH | SAFE-BENCH |
| records | `Records::create/row/finish` | 默认 | 只新建文件，按 RFC 4180 转义、LF 结行；finish 消耗 writer 并传播 flush 失败 | present | exported | unspecified | records,fixture | WS-BENCH | SAFE-BENCH |
| prepare | `Output::open/plan/check/finish` | 默认 | 阶段决定分片，校验单位与摘要，显式 finish；单片写完不代表整组封存 | present | exported | unspecified | output,fixture | WS-BENCH | SAFE-BENCH |
| observation | `Observation、Output::observation` | 默认 | 不支持时无数值，记录原因；不将缺测写成零 | present | exported | unspecified | output,fixture,audit | WS-BENCH | SAFE-BENCH |
| refusal | `Failure、Output::failure` | 默认 | 记录预期拒绝、完成前缀和余额；业务方须另证内容与归还，不把异常当样本 | present | exported | unspecified | output,fixture,audit | WS-BENCH | SAFE-BENCH |
| timed | `Output::execute` | 默认 | 对整个测量回调计时；失败或校验不符不能作有效样本 | present | exported | unspecified | clock,fixture | WS-BENCH | SAFE-BENCH |
| interval | `Output::execute_timed` | 默认 | 回调提供不重叠时段总和，超过外层墙时拒绝；时段和摘要不能证明实际迭代数 | present | exported | unspecified | clock | WS-BENCH | SAFE-BENCH |
| pin | `pin_current_worker` | Linux | 调用线程在允许集中选核、设置并回读单核掩码。失败返回错误，不自动恢复原掩码 | present | exported | unspecified | pin,tree,hash | WS-TARGETS | SAFE-BENCH |
| pin.other | `pin_current_worker` | 非 Linux 宿主 | 函数存在，返回 Unsupported；不是驱动可运行承诺 | present | exported | unspecified | pin | WS-TARGETS | SAFE-BENCH |
| adapter.off | `HostSystem` | 默认 | 未打开适配，不因使用工具而自动选择 Core 分配器 | present | not-exported | unspecified | host,manifest | WS-BENCH | SAFE-BENCH |
| adapter.alloc | `HostSystem: Allocate` | host-allocator | 显式 System，按非零请求申请未初始化存储；空指针转 exhausted，不安装全局分配器 | present | exported | unspecified | host,tests | WS-BENCH | SAFE-BENCH |
| adapter.free | `HostSystem: Release` | host-allocator | 须有唯一活块及原始请求，交还同一域；使用默认 resize，不代表原生 realloc | present | exported | unspecified | host,tests | WS-BENCH | SAFE-BENCH |
| adapter.trees | `TreeSuite::run、TreeProvider、TreeMode、Tree、TreeWord、TreeShape` | host-allocator | 叶入口选择执行轨道，静态适配两树的键值族；共用 std 对照与预期摘要 | present | exported | unspecified | trees,tree | WS-BENCH | SAFE-BENCH |
| adapter.meter | `TreeMeter` | host-allocator | 提供计数及拒绝注入；仅由审计入口显式安装，不随依赖的 feature 自动安装 | present | exported | unspecified | trees,audit | WS-BENCH | SAFE-BENCH |

宿主适配的义务仍以 [Core 包内契约](../../crates/allocx-core/src/invariants.md#C1) 为准。
测试只对 64 B、64 B 对齐做一次成功申请和归还，没有注入 System OOM。Linux 亲和性
函数向内核传当前线程和按字节计的有效缓冲区，回读成功而非仅发出系统调用才算设定。
没有验证 CPU 热插拔或所有内核掩码大小。独立于此，树的审计计数器使用进程全局
System 适配，要求单 worker、不嵌套、排除夹具及无关分配；归零只说明该窗口的计量。

## 驱动和结果

以下为仓库工具入口，不是 Rust 库导出。H 为 `x86_64-unknown-linux-gnu`。
控制和筛选的等号反例见[判读说明](../benchmarks/README.md#benchmark-policy)。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| list | `scripts/bench.py list` | Linux | 按 workspace metadata 列可选项；不能据登记数推断运行成功 | present | exported | unspecified | driver,inventory | WS-BENCH | SAFE-BENCH |
| run | `run` | Linux，实际能力匹配 | 输出到源码树外的新目录；先验证身份、计划和摘要。--lanes verify 只预检 | present | exported | unspecified | driver,tree,hash | WS-BENCH | SAFE-BENCH |
| fixture | `self-test、protocol_fixture` | Linux，synthetic | 合成协议自检，包括错误路径和打包探针；不评价业务性能 | present | exported | unspecified | manifest,fixture | WS-BENCH | SAFE-BENCH |
| verify | `verify` | 已封存结果目录 | 离线核摘要、行数、配对和一致性并复算，不执行被测程序，不认证来源 | present | exported | unspecified | seal,offline | WS-BENCH | SAFE-BENCH |
| align | `align` | 两份同政策结果 | 核计划，不比实际完成轨道，不产生树间 AX；一边仅预检也能对齐 | present | exported | unspecified | seal,align,asym | WS-BENCH | SAFE-BENCH |
| tree | `btree_ops、bplus_ops` | tree-v1；timing 与 audit 分开 | 两树共用案例和分母，分别对照 std；预检不证明计时或 full 审计发生 | present | exported | unspecified | trees,tree,audit | WS-BENCH | SAFE-BENCH |
| hash | `hash_ops` | swiss、simd、chained；core | 各自预检 Core-26。full 无定义，SIMD 须匹配实际能力；维护不计入主表 | present | exported | unspecified | hashes,hash | WS-BENCH | SAFE-BENCH |
| guest | `numa-guest` | Linux，两节点客机 | 双方向核验观测；不是物理宿主 NUMA 性能证明，本轮未运行 | present | exported | unspecified | guest | WS-BENCH | SAFE-BENCH |
| legacy | `Git baseline、写回 Markdown` | 无入口 | 旧自动化已移除；独立运行不能补成配对 | removed | not-exported | n/a | driver | WS-BENCH | n/a |
| formal | `正式达标判定器` | 包括 full | 无自动放行能力，gate 固定 not-applicable。历史政策另待裁决 | absent | not-exported | n/a | policy | WS-BENCH | n/a |

## 证据

树协议迁至 [src/trees.rs](../../crates/allocx-bench/src/trees.rs) 后，`trees`、`tree`、`audit`、
`align` 与 `asym` 的坐标和复核结果来自 `08a2057`，Rust 1.100.1。其余条目保留
`344263e` 的源码坐标及 `0b31a08` 的历史实跑，Rust 1.100.1、Python 3.14.10；
不把旧测量指纹移给正文变动后的树。`<new>` 指每次不同的外置新目录。树把 `T` 分别换成
`btree`、`bplus`，`V` 分别换成 `timing`、`audit`；Hash 的 `V` 取 `swiss`、`simd`、`chained`。
每个目录均另外运行离线 verify。这里的 native 指原生执行了相应命令，不等于实测速度。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| manifest | `crates/allocx-bench/Cargo.toml:1-41, Cargo.toml:3-71` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| config | `crates/allocx-bench/src/config.rs:12-193` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| records | `crates/allocx-bench/src/harness.rs:12-126` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| output | `crates/allocx-bench/src/harness.rs:129-304` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| clock | `crates/allocx-bench/src/harness.rs:308-471` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| pin | `crates/allocx-bench/src/lib.rs:26-100` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| host | `crates/allocx-bench/src/lib.rs:102-125` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| driver | `scripts/bench.py:180-211, scripts/bench.py:734-818, scripts/bench.py:1076-1141` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| seal | `scripts/bench.py:647-731` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| policy | `scripts/bench.py:579-644` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| guest | `scripts/bench.py:951-1066` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| trees | `crates/allocx-bench/src/trees.rs:30-179, crates/allocx-bench/src/trees/meter.rs:21-71` | source-only | 按 cfg | `n/a` | 08a2057b01cac56a1754bb89e25c2e113009d908 | unknown |
| hashes | `crates/allocx-hash/benches/suite/runner.rs:7-80` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| deps | `scripts/check-dependencies.sh:37-54` | compile | H | `CARGO_NET_OFFLINE=true sh scripts/check-dependencies.sh` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| tests | `crates/allocx-bench/tests/protocol.rs:15-50` | native | H | `cargo test --offline --locked -p allocx -p allocx-bench --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| inventory | `scripts/bench.py:180-211` | native | H | `python3 scripts/bench.py list` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| fixture | `crates/allocx-bench/benches/protocol_fixture.rs:1` | native | H | `python3 scripts/bench.py self-test --out <new>` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| offline | `scripts/bench.py:647-716` | native | H | `python3 scripts/bench.py verify --input <run>` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| tree | `crates/allocx-bench/src/trees.rs:62` | native | H | `python3 scripts/bench.py run -p allocx-T --bench T_ops --variant V --part all --size smoke --lanes verify --out <new>` | 08a2057b01cac56a1754bb89e25c2e113009d908 | pass |
| hash | `crates/allocx-hash/benches/hash_ops.rs:35-79` | native | H | `python3 scripts/bench.py run -p allocx-hash --bench hash_ops --variant V --part core --size smoke --lanes verify --out <new>` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| audit | `crates/allocx-bench/src/trees/audit.rs:43-73` | native | H | `python3 scripts/bench.py run -p allocx-T --bench T_ops --variant audit --part all --size smoke --out <new>` | 08a2057b01cac56a1754bb89e25c2e113009d908 | pass |
| align | `scripts/bench.py:719-731` | native | H | `python3 scripts/bench.py align --left <btree-V-preflight> --right <bplus-V-preflight>` | 08a2057b01cac56a1754bb89e25c2e113009d908 | pass |
| asym | `scripts/bench.py:719-731` | native | H | `python3 scripts/bench.py align --left <btree-audit-run> --right <bplus-audit-preflight>` | 08a2057b01cac56a1754bb89e25c2e113009d908 | pass |

- `tree`、`align`：每树计时计划 139 行、审计计划 60 行，按 variant 对齐；计时样本都是 0。
  `hash` 三个变体各 26 条检查，也没有计时样本。
- `audit`、`asym`：两树 smoke 实跑各有 420 条指标、40 条预期拒绝；另用 B+ 预检时两者都是 0。
  `align` 仍核对通过 60 行。这一不对称对照只核对计划，不能单靠 align 推断执行轨道或速度。
- 未运行 full、独立硬件计数、其他平台原生、真实 NUMA 或正式性能验收。

本页安全列如列出 `SAFE-BENCH`，指[组件论证与缺口](../safety/review.md#SAFE-BENCH)，不是单项安全签收。
