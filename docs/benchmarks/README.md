# allocx benchmark 协议

Linux 的 affinity、线程 CPU 时间、perf 与页锁使用 [allocx-sys 的可选 bench 原语](../status/allocx-sys.md)；放置验证、权限判断、单位和 CSV 仍由台架负责。

这是开发仓库的基准规范，不是性能报告。公用驱动、仓库专用辅助 crate 和业务套件都已接入。使用 `python3 scripts/bench.py list` 查看各包当前登记的目标、变体和轨道。旧门面基准、旧运行器、历史结果和 Git baseline 自动化已移除。门面仅保留其他组件无法单独覆盖的新组合入口。

## 首次运行

需要 Linux、Python 3.12+ 标准库和仓库 Rust 工具链。所有目标均通过 `cargo metadata` 发现。新结果目录必须不存在，父目录必须存在，且在源码树之外。没有必要把结果复制回仓库。

```sh
python3 scripts/bench.py list
out="$(mktemp -d)"
python3 scripts/bench.py self-test --out "$out/protocol"
python3 scripts/bench.py verify --input "$out/protocol"
```

`self-test` 跑的是合成负载，不衡量 allocx 的任何实现。它还验证离线复算、篡改检测、目录覆盖拒绝、CSV 特殊字符、进程超时、SIGTERM 回收、不完整配对无法封存、相同锁的跨进程互斥，以及仓库内可用而发布包不携带的 bench 打包边界。CI 不按合成计时排名。

运行业务套件时，用 `run -p <package> --bench <target> --variant <variant> --part <part> --out <fresh-path>`。同包有多个匹配项时必须选择一个。没有注册项时失败，不打印空的成功表。没有 `--baseline-commit`、`--no-update-doc` 或自动搜索 Git 版本；使用的始终是当前源码。独立结果不可冒充配对样本。每个套件内可以保留同轨 std 或其他语义相等的对照。

## 配置和运行窗

| 参数 | 含义 |
| --- | --- |
| `--lanes` | 逗号分隔声明的 timing、tail、space、structure、pmu、metrics、failure；verify 始终先执行，单用 `--lanes verify` 可预检而不计时 |
| `--size smoke\|small\|full`、`--items` | 默认 small。显式 items 为 custom，不能和 full 同用；无正式选取规则的套件拒绝 full |
| `--seed 1,2,3` | 固定互异的 u64 种子，支持十六进制 `0x`；smoke 默认 1，其他默认 1/2/3 |
| `--warmup-ms`、`--batch-ms`、`--pairs` | small 默认每侧 100 ms 非计时预热、每侧每批 ≥10 ms、每种子 8 个 AX 对；smoke 为 0/1/4，full 起步 100/50/16。套件可给出更长下限；采样总对数须为 `4 × seeds` 的倍数 |
| `--cpu N`、`--cpus LIST`、`--threads N` | 默认首个允许 CPU，非固定 CPU 0；支持逗号及闭区间。选择与线程数等量的允许核。多 worker 按 `config.inputs().cpus[worker]` 调用 `pin_current_worker` 并核对 |
| `--lock PATH` | 大于环境 `BENCH_LOCK`，再回退宿主临时目录下的用户级锁。同机合作者必须选择同一路径，例如本机使用的共享锁；不要每个 worktree 一把 |
| `--llc-bytes`、`--memory-bytes` | 显式 LLC 字节与可用内存上限。无显式值时读取所选核共享 LLC、MemAvailable 与可得的 cgroup v2 层级上限。full 缺失时失败 |
| `--param name=value` | 属于套件的枚举或整数扩展，必须在清单登记类型和值域；业务组合校验由套件负责 |
| `--timeout-s` | 每个构建、锁等待、子进程的最大秒数，默认 1800 |

明确 CLI 优先于 suite 与公用默认；不符合声明和能力的参数报错。编译缓存可通过 `CARGO_TARGET_DIR` 单独指定，通常应位于源码树之外。构建使用固定 `--profile bench --no-default-features --target <native-host>` 和声明的 feature 集，锁定依赖；检查 Cargo 真实 artifact、feature 与可执行文件自报身份，固定本次二进制后才测量。独立 runner 间的发布“版本比较”不是这个协议的职责。

构建、离线缩减与静态检查持共享锁，预检、预热、校准、正式计时、长尾、空间和硬件计数持排他锁。锁等待不计时。记录锁、CPU、SMT、LLC、NUMA、系统负载、工具链、实际 feature、编译环境和输入/二进制指纹。未知核拓扑标为 unknown，不保证混合 CPU 的可比性。默认拒绝同时选择同一物理核的 SMT 同胞和已观测到的混合核。进程退出或超时先清理子进程组再释放锁。CPU affinity 不等于宿主独占，锁只约束合作任务。 只验证运行和 CSV 的开发态 smoke 可以用外部各自的临时锁并行；这些样本不用于性能结论。Windows、Android、裸机可另做生产和交叉构建验证，不能将其视为本驱动的原生测量。

## 接入方式

把 Rust 入口和模块放在实际拥有实现的 `crates/<package>/benches`，显式 `[[bench]]`、`harness=false`、`autobenches=false`。公共 `allocx-bench` 仅作为 path-only dev-dependency；可选 `host-allocator` 提供 System 的显式 adapter，并保留 Core 默认 resize 路径。它不安装全局分配器。空间轨若使用全局计数，在测量二进制自行选定，不能进入生产代码。发布包将 `/benches/**` 排除（或维护既有 include），禁止归档中残留一个缺依赖的 bench；(release 产物和仓库内 Cargo target 各自验证)。

以 `crates/allocx-bench/Cargo.toml` 的 fixture 注册示例为准。每个 target/variant 只声明该构建能执行的 lanes、每个 part 的 case ID 与限制，`case_lanes` 建议显式枚举。纯 timing、诊断、失败或 panic-api 可用独立 variant/feature 目标，不能靠 all-features 混运行。程序用 `BenchConfig::parse` 识别阶段，`identity` 打印 `1,package,target,variant,capability`；实地按 cfg 返回能力，不伪造 SSE2 或其他后端。计划用 `Workload` 声明输入摘要、预期结果、配置、单位、准备边界以及可比较的参考。只用同能力路径作参考，不为了计算比值改变操作语义。比较增长时，分开显式 allocate/copy/release、重写 resize 和原生 realloc，记录容量序列、复制区间数和搬移量。

执行端实现 `plan`、`verify` 和登记的实际阶段；`Output` 强制每阶段在控制器专用空目录创建新分片。verify 检查准备、终态、释放与输入摘要，不能把生成并消费同一个错误轨迹当作对照。 `Output::execute` 的参数为计时代码闭包，每次调用必须执行指定的完整迭代次数，返回一次逻辑轨迹的单位数与摘要。按负载说明还原前态、布置夹具、消除优化，尽量把与目标无关的 I/O、摘要构造及昂贵的状态检查放到计时窗外；批次原始计数不能记成一个单操作样本。

- 经典 B-tree、B+ 各自与标准树比较，保留 69 standard + 70 layout/树，搜索、插删、替换、范围、API、布局；同构建方式空间对照。`full` 预检只计算工作集下界，配套审计才验证两侧实际存活请求。small、子集与单独的诊断都不能据此放行。见[控制、筛选和正式判据](#benchmark-policy)。
- 哈希分开构建 Swiss 标量、Swiss SSE2 和实验性 Chained，见[同轨测量](#hash-measurement)。
- 单集合归 `vec/string/deque/binary-heap/box/cow/rc/arc` 本包；LinkedList 与 VecDeque 同属 deque。Arena/Buddy/Slab 各测自己的缓存与空间/回收策略。Quota/Stats/Sync/Lock/Cache/Shard 分开独立算法和线程控制；VM 与 NUMA 不混淆提交、逻辑归还和实际驻留。需要同时使用多个包的端到端问题才允许新建门面组合基准，不恢复已删除的原实现。
- NUMA 两节点 QEMU 用 `numa-guest` 调用 `numa_ops:placement` 的 `guest` part。两个读核方向分别验证五次独立冷租约的实际页面节点；不解析旧文本，宿主核对两份封存 CSV 的每次观测。保留 exit-code、日志和双向证据，不用虚拟节点结果评价宿主物理 NUMA。

树的 `benches/adapter.rs` 将具体类型静态绑定到 `allocx-bench/src/trees.rs`。计时与审计由叶入口选择，只有审计入口安装全局计量器。共用案例、种子、工作集、分母与等价操作见 [tree-v1 协议](../../crates/allocx-bench/benches/TREE_PROTOCOL.md)。 对两份以相同配置生成的结果运行 `python3 scripts/bench.py align --left <经典树结果> --right <B+ 树结果>`，离线核对两边已封存的案例、种子、分母和轨迹。`align` 核对 policy、计划键、规模、准备、分配器、参考、单位、摘要和预计对数。它不比较两边实际执行的轨道：一边跑 audit、另一边只跑 `--lanes verify`，也可能对齐 60 行。先查 `run.csv` 的 `requested_lanes` 和实际样本、指标及拒绝行。两次独立运行不是两树之间的配对样本；各树的 AX 各自相对 std。

<a id="hash-measurement"></a>
## SIMD：按操作和长度比较

`simd_ops` 测定宽掩码与切片操作，Hash 的 `simd` variant 单独测真实容器，不以切片探测结果代替固定掩码身份。它的 `baseline` 仅使用编译期承诺，`runtime` 在宿主满足[初始化条件](../safety/simd.md#SAFE-SIMD)时显式探测。两者的 identity 均声明构建能力 `dispatch-v2`（策略 `simd-v2`），不是指令集承诺；旧 `dispatch-v1` 数据仍按原含义读，不能直接拼成跨版本配对。请读 `plan.csv` 的 setup：它记录每一对的实际选择、宽度、自动门槛、单位、余数、模式、跳过项和原因；硬件不支持或输入太短时可能是同一叶函数。只在同一二进制内解释 AX。

```sh
python3 scripts/bench.py run -p allocx-simd --bench simd_ops --variant runtime \
  --part scan --size small --lock "$BENCH_LOCK" --out "$OUT"
python3 scripts/bench.py verify --input "$OUT"
```

| part | 配对与分母 |
| --- | --- |
| fixed | 一组 16 字节分别测一、二、三个精确掩码；普通 Rust 与编译基线 `Block16`，每调用一次。 |
| scan | 未命中长度 15/16/17、31/32/33、63/64/65、127/128/129、255/256/257、1024、4096、65536；另有 N 项字节与 u32 首、中、尾命中及未命中。零命中、稀疏、密集、全命中的计数输入独立构造。A 默认窄路径，X 显式候选。 |
| compare | 等长同值、首项/中间/末项不同；分别用默认路径和普通切片比较对照候选。 |
| transform | 异或两次恢复起始状态，先验整段中间值和还原值，每轮两次调用；另用禁用 AVX-512 的候选作窄对照。 |
| rotate | 较大缓冲区内轮换位置的异或，与重复处理同一地址的结果分开解释。不假设工作集命中某一缓存级。 |
| same-leaf | 同叶比较：15/17/31/63/4096 B，预绑定对自动、外提快照对每次 current。 |
| dispatch | 迭代器对默认、外提句柄对每次 current、候选自动分派对预绑定；N 项与最多 16 项交替的混合轨迹每轮两次调用。 |

`smoke` 取 N=129，`small` 取 4096，`custom` 可指定 1…67,108,864。除 u32 按元素外均为字节。早退仍报告每调用，不把全长当扫描量。输入生成、首次初始化、资格绑定在计时外。冷初始化另用新进程单次测量，不能清空共享缓存来造样本。不得由单机、单尺寸的提速晋级默认路径，也不能把选择分支成本误作 ISA 内核本身的成本。

## 哈希同轨测量

`hash_ops` 的 `--part core` 分 `swiss`、`simd`、`chained` 三个 variant，各自用相同的 builder、种子、输入顺序和操作语义对照 std。受控 builder 是实验输入，不是默认安全建议。SSE2 需编译目标、静态 `Block16::BACKEND` 和原生运行检测均满足条件；不能拿标量回退补位。单 worker，`smoke` 的基数 N 为 1,024，`small` 为 16,384；自定规模不变成 `full`，本套件不支持 `full`。

- **Core-26**：Map、Set 各 13 格。按 `floor(N × 档位 / 1000)` 取逻辑元素数；750、875、950 各测 hit、miss、churn，875 另测 scan、repeat、reserve、grow。档位不是后端实际填充率。API、布局、collect、尾延迟、空间与故障观测不加进这 26 格。
- **独立计量**：先核轨迹和终态，再分开报告计时、存活请求、操作峰值、物理槽位、探测和失败前缀。预算拒绝与上游失败分列，记录退回输入和余额。没有同等恢复协议的 std 操作不拿来算比值。计数器、诊断、维护和拒绝都不得混入纯吞吐。
- **维护回放**：`hash_maintenance` 的 replay 分别记参考 N、目标活数、实际插入和完成的替换轮数。`reserve` 先预留再轮转，`equal` 在此基础上对各后端应用同一字节限额（Map 为 `17N+16`，Set 为 `9N+16`）；`growth` 从空表逐项增长，`growth-equal` 在相同限额下增长。增长轨不轮转。单列预留或插入拒绝及成功前缀；单独的 rehash 观察重建成本，不用最终大小代替旧表、新表、临时索引同时存在的峰值。

## 有序哈希 IndexMap / IndexSet

`allocx-indexmap/indexmap_ops:ordered` 的 timing part 用固定 `indexmap 2.15.0`、显式
同种子 builder 与相同 rank 删除语义作对照，验证双方的顺序摘要与独立线性向量一致。
smoke 取 64 项，small 取 4096 项；另有固定 1/8/14/15/28/29 项边界。双方使用 System
资源；参考经 Rust 全局分配，候选的显式 HostSystem 使用默认申请/复制/归还，增长不是同
realloc 轨迹。计时单线程，准备与变更后的终态摘要在计时外；复合 churn 每次删除加一次追加。尾删、
补位与 churn 以半表轨迹摊薄夹具准备，前/中保序删除最多 128 次。
`ordered` 测试默认标量控制组；另选 `ordered-sse2` 时独立启用 `simd`，核对实际编译的
`Block16` 和宿主 SSE2。两种构建不得混作同一组配对样本。

`--part maintenance --lanes structure` 使用同 hash 的不同键，分别构造 48、111 和 895 个墓碑，
删除后只留一个键，再要求超过原插入保证。端点最多允许两张活票；原地清理不领新目录票。
另有 96 个墓碑且须同时续签条目的案例，验证只续签一次。输出清理前后的槽数、墓碑、
精确请求和授权、操作期间发行/续签次数；这些是容器或端点实测，不是 RSS、探测次数或时延。

audit 单独记录 14→15 项双块扩容的同时存活请求峰值（不是 RSS），真实 Buddy 下五项
`Exact` 与有界授权的续签和搬移，以及目录签发和 Prefix 续签分别拒绝时的精确账款与输入回收。
空间和拒绝样本不进入速度比值。

## 直接 SlotMap

`allocx-slotmap/slotmap_ops:direct` 的 `timing` part 仅比较直接表与上游 Basic SlotMap
1.1.1：当前表的键在设计上永不回绕，但这不是计时中制造的输入差异。两边使用 System、
默认分配/复制/归还式改容，分开测预留插入和从空增长。准备好的查找分别测活键和全部重用后的
旧键。热槽重复替换与打乱顺序的均匀替换，分母均为一次删除加插入。扫描按活项归一，
另保留历史槽数和四档稀疏/聚集形态；不把历史扫描的槽数当作活项分母。清空重填在计时窗外
验证旧键均失效。当前配对负载是 u64，不代表其他类型和布局。

`audit` part 独立测 Buddy 单根与 24 B 负载，分别输出精确、允许 excess 和有界的请求/授权/
完整槽/续签尝试；另注入增长拒绝，验证原票及输入留还。访问授权不等于物理驻留或所有引擎
向上游实际保留。smoke verification 不必请求计时；通过表示轨迹和输出可以复核，不表示速度达标。

## 有序 IndexTree：按真实访问节点而不是历史槽位归一

`allocx-indextree/indextree_ops:direct` 的 `timing` part 使用同一 System 与
allocate/copy/release 路径，同轨比较 upstream indextree 4.9.2 的 checked 结构写入、
新值插入和读取。挪动已有节点、拒绝成环、建树、遍历、提升和销毁的准备/验证均在
计时窗之外（流式建树计入增长）。稀疏根保留固定顺序与存活集合，比较 O(活根数) 的根链
和上游过滤历史槽。数据用 8 B 或 256 B 值；不以槽序遍历冒充森林序。保留世代的 clear
没有等价上游对照，只记录绝对时间。

`audit` part 单独检查 Buddy 请求/授权、完整槽、三类 payload 布局、拒绝与原票归还；
不把授予范围冒充 RSS，也不把未提供的搬迁计数写成零。验证模式覆盖轨迹和 CSV，
不是速度达标。目录和启动手法与其他套件相同（`--part timing`、`--part audit`、
`--size small`），控制窗之外不做性能推断。

<a id="graph-measurement"></a>
`indextree_ops:direct --part roots` 单独比较旧 `roots()+get` 与带值的
`root_entries()`，原 timing 中的读路径不变。主对照为同一森林、不同入口；另有未编辑
全根对上游 4.9.2 的同轨对照。删除留洞与活子节点形成不同的稀疏情况；同首尾乱序、
高世代复用、两个根、单步和反向都报告自身的耗时。各臂以独立根顺序数组校验有序摘要；
仅 ID 一项是同实现控制，不是加速成绩。前向完整 `fold`（包括 `.for_each()`）
才有已验证的地址步进；手写 `for` / `next()` 与反向读取仍沿链，不能把前向折叠的结果
当成它们的加速，也不改变原 `roots()+get`。时间不含建树和析构。

`--part root-protection` 分开输出 12 个对照：1 个或 64 个根、256 B 值、只占物理中段的根、
随机重排、删除留洞或活子节点形成的 10%/50% 根，以及每次改序后 1/8/64 次完整读。
混合样本中的一次循环移走首根再移回，两次改序都计时；每种状态读相同次数，以两个顺序各自的
独立摘要验收。不在查找路径上加入持久证书，也不改变根序。

## 双回链 Graph

`allocx-graph/graph_ops:adjacency` 的 `directed` 与 `undirected` 记录各自的配对结果。默认
参考是 petgraph 0.8.3 的 StableGraph；额外用密实 Graph 对照预留插入和全表扫描，但不拿
密实、会迁移索引的删边冒充相同身份契约。计时用真实已知 EdgeId：最旧边轮转分别测不同
星型度数，另留最近边、预留/增长、带洞的 256 B 权值扫描与链/星 BFS。一次 churn 的分母
为 unlink+link，不能解释为纯裸摘边纳秒。两边提前准备逻辑 ID 轨迹；已预留插入排除准备，
BFS 包含访问位 reset 和走后求和。另计链、星和环三种 DFS：两侧预热可复用工作区，
计时含重置、遍历和访问权值求和，不含造图和首次申请。环有一条末节点回到根的真实边；
不是把同一个线性样本重新命名。分母均为产出的活节点；摘要不约束两库的兄弟遍历顺序，
递归先序另由正确性用例检查。噪声格不用于宣布收益。
`visit-sets` 对同一张冻结的有向链比较 sorted sparse（candidate）和 dense bitmap（reference）；
固定活节点数，分别留下 1/1、1/8、1/64、1/1024 的槽，另测跨度比 1024 但仅 4 点可达。
计时含重建访问表和读权值，初次分配、造图、造洞排除；`--lanes timing,space` 分开记录两域请求和授权。
执行 directed/undirected 时显式传 `--lanes timing`；audit 用 `--lanes space,failure`。

`audit` 单量两表请求、授权、活动及历史槽，独立验证续签拒绝不花掉输入或改边、严格归还
不变。没有等价失败契约的上游操作不报比值。smoke 只验证输出；small 起步，不规定正式性能目标。

## 结果与判读

表格为 UTF-8、CSV 标准转义、LF，固定列头以及同一个 schema_version 和 run_id；整数十进制，未测/不适用的值留空，不混作零。正式结果仅有下列表，失败目录可以额外保有诊断。原始纳秒是单调时间，不把墙时钟差作为运行时长。

| 文件 | 主键或说明 |
| --- | --- |
| `run.csv` | scope、scope_id、key（参数来源、实际环境、构建、输入指纹、窗口、各轮下限） |
| `plan.csv` | case_id、seed、lane；记录大小、包/目标/variant、单位、案例设置、分配器、轨迹与结果摘要、预计对数、构建 ID |
| `checks.csv` | case_id、seed、lane；计时前验证结果、分母和计划一致 |
| `samples.csv` | case_id、seed、lane、attempt、block、phase、pair、side；含顺序、实现、迭代数、有效单位、纳秒、摘要、状态、长尾序号 |
| `metrics.csv` | 原始观测，场景阶段、数据源、质量、单位和值；缺指标写 unsupported 及理由 |
| `failures.csv` | 预期拒绝、步骤、原因、完成前缀、返还及活字节前后、内容摘要；意外错误不能算成功证据 |
| `summary.csv` | 各 case 和测量轮的统计；保留方法、对照有效性和质量，不汇总不相干 workload |
| `manifest.csv` | 表文件名/数据行数/字节数/SHA-256；最后一行只有完整可验证的运行才是 complete |

按整对份量归一化，用 `(candidate_ns × reference_units)/(reference_ns × candidate_units)`，不钳位 sub-ns，也不把两个中位数相除。当每侧超过最小有效批次后，AA、XX 和 AX 均正反顺序平衡；任一侧短则整对拒绝并扩批。每格同种子与顺序分层，完整对为采样单位，固定种子重采样 10,000 次，按百分位报告 95% 区间；不是全体格的同时置信带。记录双方中位数和 MAD。无自然参考的 case 只报绝对值。尾延迟只用独立单步样本，不从吞吐数据推算；报告样本数、读钟开销（由套件测量）与 nearest-rank p50/p95/p99/p99.9/max。带计数和诊断的路径不混入吞吐。

运行成功代表请求的表完整且通过校验，不代表速度达标。`verify` 是只读的离线校验和重算，不运行被测代码、不追溯历史版本。缺项、错摘要、错误种子、重复键、错误列或失败 manifest 不被接受。退出 2 表示请求或证据格式不合法，1 表示运行失败，0 表示入口成功。

<a id="benchmark-policy"></a>
## 控制、筛选和正式判据

先看 `summary.csv` 的 `metric`、`control`、`decision` 和 `gate`，再解释区间。A 是具名参考，X 是候选。以下均对**单格** 95% 配对区间 `[low95, high95]` 判断，不将显示值四舍五入再比较。

| 问题 | 条件与读法 |
| --- | --- |
| 两组自对照稳定吗？ | AA、XX 各自满足 `low95 ≥ 0.95` 且 `high95 ≤ 1.05`，合起来才是 `stable`。任一越界即 `noise`。 |
| AX 值得继续看吗？ | 非 smoke 且稳定：`high95 < 1.05` 为 `pass`，`low95 ≥ 1.05` 为 `slow`，其余 `open`；控制不稳则 `noise`。先确认 comparator，不一定是 std。 |
| 是正式结果吗？ | 不是。驱动的 `gate` 为 `not-applicable`，包括 full。smoke 的 AX 决定为 `not-applicable`，合成自检为 `synthetic`。无成对参考的 `absolute` 不参与筛选。 |

非 smoke 首轮任一自对照越界且原批下限不超过 30,000 ms 时，驱动把批下限加倍，整组计时和尾延迟至多再跑一次，不重采非计时轨。保留两轮，以 `selected_attempt` 为准，不能择优。超过上述批下限时不重试。见[配对归约](../../scripts/bench.py#L579-L644)和 [采样循环](../../scripts/bench.py#L787-L810)。

**历史树验收口径，仅供解释；是否沿用待 [BENCH-POLICY 裁决](../governance/open-issues.md)。**
该口径要求每棵树独立以 `--size full --part all` 和同能力分配器比较 std，关闭诊断计时，并由同配置的独立 full audit 实测每一族、每种建树方式的两侧存活请求分别达到 4 倍目标 LLC。按全部 139 格逐格判断：`high95 ≤ 1.05` 才算通过，`low95 > 1.05` 判失败，其余未决；全部通过才满足旧速度条件，不能取平均。B+ 布局点查的硬件事件另按 workload 报告，排除建树；无支持记录原因，不填零。预检、部分轨道、对照不稳或缺证据都不能据此放行；这不是 Hash 的门槛，也不替代安全验收。

例如，两个自对照都为 `[1.05, 1.05]` 时仍稳定。若非 smoke 的 AX 也是该区间，当前筛选为 `slow`；若 AX 为 `[1.02, 1.05]` 则为 `open`。两者都符合旧口径的单格数值条件，却都不能由此宣布正式通过。

核对输入身份时注意，`source_fingerprint` 包含各包的源码、bench、测试、示例及安全文档。相关文档变动也会改变指纹；旧结果不能改标为新输入。离线校验只能说明记录内部一致，不证明二进制来源、工作负载语义或任何发布决议。

### RangeMap：共同覆盖函数，时间、空间和失败分别取证

`allocx-rangemap/rangemap_ops:compare` 对照固定 `rangemap 1.9.0`。双方使用
System、同一乱序访问或写入序列、非空半开边界、同值相接归并。small 默认 256 个稀疏段；
和宽度无关的图形参考逐点计算规范段，验证点结果、原整段、截断间隙或编辑后段序的 checksum。
17 个计时用例分开单点命中/未命中/段末、0/1/16/全表重叠、短/长间隙、稀疏插入、等值桥接、
全擦、热点小窗、高碎片、无变化编辑、256 B 值的小窗覆盖，以及长达 252 B 公共前缀的端点比较。单位为每次用户操作而不是访问的段数。
查询排除初始填充，写入排除初始填充、结果校验与表析构；局部预留、边界迁移和操作内的旧项清理仍计在写入内。
rangemap-v2 的 space 轨记录前、峰、后请求字节，实际申请次数、退休/输出数、幸存项值地址变化及 Clone；
地址变化不是汇编复制次数，请求字节不是 RSS。另在 256/4096 段的首、中、尾检查同叶覆盖零次结构申请。
failure 填满叶后拒绝第二次改形申请，验证原拥有型输入与旧映射。v1 的重建空间与失败数据不拼接。运行和重验：

```sh
python3 scripts/bench.py run -p allocx-rangemap --bench rangemap_ops --variant compare --part all --size small --cpu "$CPU" --lock "$BENCH_LOCK" --out "$OUT/range"
python3 scripts/bench.py verify --input "$OUT/range"
```

不能用全表复杂写的一个样本推断已有局部替换，不能把不同 K/V 或其他上游版本的比值混为一谈。

## ThinVec：单字句柄与持块的代价

`allocx-thinvec/thinvec_ops:direct` 的 `timing` 以同端点、同预留策略的 allocx Vec
为主要参考；动态组的两方都是 `&dyn Release`。另两格以固定的 Mozilla thin-vec 0.2.21
对照，其系统 realloc 与 allocx 的后端协议不同，不能把增长差异全归给头布局。
空/10% 一项/50% 四项/90% 十六项分别测构建，清空保留、乱序查长度和连续扫描将准备排除在外。
pop、移动已有宿主、克隆分别计时。small 为 256 个宿主，长扫描另取 4 条 256 项序列；
配对分母/析构是否在窗内均见 plan.csv 的 unit/setup。

`audit` 的 `space,failure` 用同一个 Buddy 配置检查带一个字节标志的宿主实际 stride；
按 100 个宿主的 stride 加 Buddy 实际占用的所有 order 字节比较**整体空间**。
对两种容器分别记请求、授权、元素字节、偏移和 live/归还数。10%/50%/90% 的 u64
之外有 u8、24 B 和高对齐的类型。根保留量单独报告，不把占用减少说成 RSS 或 OS
物理释放。限额拒绝另报事务前后的请求。仅提交运行入口；CSV 输出到调用方指定的位置。


例：从项目根执行 `python3 scripts/bench.py run -p allocx-thinvec --bench thinvec_ops
--variant direct --part timing --lanes timing --size small --cpu 14 --out "$OUT/time"`
（命令写成一行）；空间与失败将参数换为 `--part audit --lanes space,failure` 并为
`--out` 选新目录。两路可分别用 `python3 scripts/bench.py verify --input 目录` 离线核验。
集合宏与 Serde 的[同域配对基准](../../crates/allocx/benches/README.md)使用同样的时间协议；受控端点的峰值和失败项另用计数夹具验证，不用时间轨迹猜测空间。

### BitVec：相同位序和位串的稠密基线

`allocx-bitvec/bitvec_ops:packed` 比较 `bit-vec=0.10.1` 的默认 `u32` 字和显式
`usize` 字。两路基线独立，不混合：增长/已预留/复用、随机读写、稀疏和稠密位迭代、计数、
异或、对齐与错位追加、LSB0 输出。主机端点与上游全局分配器的增长或 realloc 可能不同；
LSB0 包括结果分配，并为上游逐字节翻转；ones 比的是返回置位位置的逻辑工作。verify 先检查
每个变更轨迹的最终位串。
新增的 all-first / all-full（仅首位清零与全一）和 ones-last 按每次查询计时，不把提前退出算作读完整表。
iter-fold 按原位序折叠；stream-reserved 在计时前为同一布尔流预留容量。这两项与原有工作负载按每个输入位计时，不把零命中除为每个输出位。
独立 audit 轨记录原始请求、已授权字节、完整字容量、活字、续签次数与已知复制量；槽 stride
是本场景的物理粒度，不是全局 RSS。拒绝收集失败位置、旧票余额和返回值；不宣称整个 allocator
峰值是一次槽申请大小。
```sh
python3 scripts/bench.py run -p allocx-bitvec --bench bitvec_ops --variant packed --part timing --lanes timing --size small --cpu 14 --out "$OUT/timing"
python3 scripts/bench.py run -p allocx-bitvec --bench bitvec_ops --variant packed --part audit --lanes space,failure --size small --cpu 14 --out "$OUT/audit"
python3 scripts/bench.py verify --input "$OUT/timing"
python3 scripts/bench.py verify --input "$OUT/audit"
```

### Hasher：分开测各键、一次性字节及真实表访问

`allocx-hasher/hasher_ops` 的 portable 和 qualified 是两次不同构建；后者为开发依赖 Swiss 打开 SIMD，前者不开。kernels 比较同种子同语义的输出：foldhash 独立整数与串行依赖链、8/16/24 B UTF-8 键、复合键；FX2 批次以独立 u64 键为单位，含结果写回；XXH3 以 byte 为单位，仅测热缓冲区。tables 在构造外只计查找，分别固定 builder 比 std 与 Swiss、固定 Swiss 比 Sip13 与 foldhash；其校验摘要来自实际查找结果，而不是要求不同散列算法产生同值。

```sh
python3 scripts/bench.py run -p allocx-hasher --bench hasher_ops --variant portable --part tables --size small --out /tmp/h-table
python3 scripts/bench.py run -p allocx-hasher --bench hasher_ops --variant qualified --part kernels --size small --out /tmp/h-kernels
```

qualified 默认使用安全初始化。在已独立证明 CPUID 可调用、所有可安排该进程的 CPU/OS 状态稳定且无能力撤销的**专用宿主**，操作者可显式传 `--param probe=qualified-cpuid`，相当于确认 [SIMD 宿主前置条件](../safety/simd.md#SAFE-SIMD)；普通托管进程不要传。选 `--param bytes=avx2` 或 `--param batch=avx512dq` 时资格不足直接报错，不把标量冒充宽内核。各 route 限定同一 seed、相同 CPU、无重叠窗口，保留 AA/XX/AX、小批次与所有回退。默认策略不使用仅凭单机交叉点推定的宽路径。不将数值哈希、内核吞吐和完整表查询混称，不把热数据结果当冷缓存结果。
