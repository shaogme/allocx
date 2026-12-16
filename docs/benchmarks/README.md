# allocx benchmark 协议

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

以 `crates/allocx-bench/Cargo.toml` 的 fixture 注册示例为准。每个 target/variant 只声明该构建能执行的 lanes、每个 part 的 case ID 与限制，`case_lanes` 建议显式枚举。纯 timing、诊断、失败或 panic-api 可用独立 variant/feature 目标，不能靠 all-features 混运行。程序用 `BenchConfig::parse` 识别阶段，`identity` 打印 `1,package,target,variant,capability`；实地按 cfg 返回能力，不伪造 SSE2 或其他后端。计划用 `Workload` 声明输入摘要、预期结果、配置、单位、准备边界以及可比较的参考。只接受素描出来的同能力参考，不为了算比值改操作语义。

执行端实现 `plan`、`verify` 和登记的实际阶段；`Output` 强制每阶段在控制器专用空目录创建新分片。verify 检查准备、终态、释放与输入摘要，不能把生成并消费同一个错误轨迹当作对照。 `Output::execute` 的参数为计时代码闭包，每次调用必须执行指定的完整迭代次数，返回一次逻辑轨迹的单位数与摘要。按负载说明还原前态、布置夹具、消除优化，尽量把与目标无关的 I/O、摘要构造及昂贵的状态检查放到计时窗外；批次原始计数不能记成一个单操作样本。

- 经典 B-tree、B+ 各自与标准树比较，保留 69 standard + 70 layout/树，搜索、插删、替换、范围、API、布局；同构建方式空间对照。small、子集与诊断不能代替完整 full 的 RFC 0003 条件。`full` 预检包含工作集下界，配套审计需要验证两侧实际存活请求。小样本或跨进程比较不会据此声明达到 RFC 阈值。
- 哈希独立 Swiss 标量、Swiss SSE2、Chained。Core-26 不混 api/layout/collect/maintenance，分开现有 replay、rehash、拒绝和空间路径；无 Git 版对版基线不冒充旧 full 筛选。
- 单集合归 `vec/string/deque/binary-heap/box/cow/rc/arc` 本包；LinkedList 与 VecDeque 同属 deque。Arena/Buddy/Slab 各测自己的缓存与空间/回收策略。Quota/Stats/Sync/Lock/Cache/Shard 分开独立算法和线程控制；VM 与 NUMA 不混淆提交、逻辑归还和实际驻留。需要同时使用多个包的端到端问题才允许新建门面组合基准，不恢复已删除的原实现。
- NUMA 两节点 QEMU 用 `numa-guest` 调用 `numa_ops:placement` 的 `guest` part。两个读核方向分别验证五次独立冷租约的实际页面节点；不解析旧文本，宿主核对两份封存 CSV 的每次观测。保留 exit-code、日志和双向证据，不用虚拟节点结果评价宿主物理 NUMA。

树的共用案例、种子、工作集、分母与等价操作见 [tree-v1 协议](../../crates/allocx-bench/benches/TREE_PROTOCOL.md)。 对两份以相同配置生成的结果运行 `python3 scripts/bench.py align --left <经典树结果> --right <B+ 树结果>`，离线核对两边已封存的案例、种子、分母和轨迹。该命令不把两次运行当作配对样本，也不报告速度结论。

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

按整对份量归一化，用 `(candidate_ns × reference_units)/(reference_ns × candidate_units)`，不钳位 sub-ns，也不把两个中位数相除。当每侧超过最小有效批次后，AA、XX 和 AX 均正反顺序平衡；任一侧短则整对拒绝并扩批。每格同种子与顺序分层，完整对为采样单位，固定种子重采样 10,000 次，按百分位报告 95% 区间；不是全体格的同时置信带。记录双方中位数和 MAD。控制区间越出 [0.95,1.05] 时，非 smoke 整组只重跑一次；留原始轮并标记最终轮，不能择优。无自然参考的 case 只报绝对值。尾延迟只用独立单步样本，不从吞吐数据推算；报告样本数、读钟开销（由套件测量）与 nearest-rank p50/p95/p99/p99.9/max。带计数和诊断的路径不混入吞吐。

运行成功代表表完整且通过校验，不代表速度达标。通用 `upper < 1.05` 是同轨筛选和控制判断，输出不会自动宣布正式达标。 `verify` 是只读的离线校验和重算，不运行被测代码、不追溯历史版本。缺项、错摘要、错误种子、重复键、错误列或失败 manifest 不被接受。退出 2 表示请求或证据格式不合法，1 表示运行失败，0 表示入口成功。
