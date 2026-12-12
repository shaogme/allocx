# 集合性能重构计划

- 状态：阶段 0 harness、完整规模诊断样本与覆盖验收通过；阶段 1 进行中（候选范围已开放，节点路径改造已实现，候选与性能门槛验收待完成）
- 范围：RFC 0003 中已实现的拥有型集合、`Cow`、共享指针与 `Weak`
- 依据：RFC 0000、RFC 0001、RFC 0003、RFC 0004 的 allocator 组合约束，以及 2026-12-04 全规模诊断基线
- 本轮范围：实施阶段 1 的 B-tree 数据结构与节点路径工作；生产默认表示保持 RFC 当前契约，候选性能结果未达标前不固化新的默认表示

## 1. 目标与约束

让 allocx 集合在同能力 allocator 对照下接近 Rust 标准库。RFC 0003 §15 要求以同能力路径作 1.05 比较；具体判定沿用基准报告：配对比率的 95% bootstrap 区间上界 ≤ 1.05 才算达标，下界 > 1.05 算未达标，其余为未决。增长操作以 std 同能力 allocate/copy/deallocate 路径作为门槛；std 原生 realloc 只作独立参考，不混入达标判断。

允许为性能调整内部表示、节点布局、B-tree 数据结构、fanout、存储后端和公共 API；候选不受 RFC 0003 v1 表示决策限制。优先评估可能改变结构或兼容性的方案，不为保留现状牺牲性能。RFC 已固定的决策不能静默改变：先修订受影响 RFC，明确失败、所有权、panic、内存占用和兼容语义，再改生产实现。若调整 `Release`/`RawBuffer` 能力，还须同步修订 RFC 0001 与 Core 安全文档。基准不达标时不得仅靠改变统计口径或把未决项标成通过。

性能改动继续满足这些条件：生产路径不依赖 Rust `alloc`/`std` 或隐式全局堆；allocator 由调用方显式提供；资源错误返还未提交输入并保留已提交内容；每个活 block 由原分配域按原 request 释放；ZST、用户回调 panic 和 unsafe 所有权继续符合修订后的 RFC 与 Core allocation contracts。每个候选同时报告分配量、请求字节、峰值/保留内存和操作时间，不能用时间收益隐去内存代价。性能数据是指定目标上的开发门槛，不构成跨平台保证。

## 2. 基线与已核实热点

当前唯一保留的日志包含 168 项 workload 和 5,070 组配对样本：BTreeMap/BTreeSet 62 项、BinaryHeap 12 项、VecDeque 18 项、Rc/Arc 14 项、Vec/String/LinkedList 54 项、Box/Cow 8 项。样本覆盖 small/cache/large 数据集、B-tree 宽 key/value 与昂贵 `Ord`、Heap reserved/growing/pop、Deque 两端及三个环绕位置、Rc/Arc 不同 Clone API 路径，以及 Box/Cow 创建和读写。

这次采集来自 `--all-features`，日志标记 `benchmark_diagnostics=enabled`。其中 harness 报告的 70 个 `pass`、97 个 `fail` 和 1 个 `unresolved` 是插桩运行标签，不是未插桩的 1.05 性能门槛结论；硬件分支/缓存计数不可用。profile 中的 moved bytes 是估算值，不是硬件 copy counter。完整数据和逐项限制见[新基准报告](../benchmarks/collections-baseline.md)。

| 集合 | 已采集覆盖 | 源码线索 |
| --- | --- | --- |
| BTreeMap/BTreeSet | 62 项：Map 41 项、Set 21 项，包含 small/cache/large 数据集、三种插入顺序、hit/miss lookup、顺序/随机删除；Map 另有宽 key/value 与昂贵 `Ord`。 | 当前 `t=8`、最多 15 个 key 的经典 B-tree；节点逐个分配，节点内二分查找，满节点插入会复制 `SearchPath` 后规划 split。列为阶段 1 候选研究重点。 |
| BinaryHeap | 12 项：三种输入顺序各有 growing push、resize 对照、reserved push 与 pop；profile 另记录 push/pop 比较数。 | `try_push` 先 reserve、比较后再次进入 `Vec::try_push`，提交时逐层 swap；pop 已先规划路径并用 hole 移动。列为阶段 2。 |
| VecDeque | 18 项：两端 growing/reserved push/pop、8→9 容量边界、前后交替，以及四分之一、二分之一、四分之三三个环绕位置和 resize helper fallback 对照。 | 表示使用 `head + len`，后端访问按 `slot_for` 映射；环绕扩容需搬移 Core circular `RawBuffer` 的两段 ranges。列为阶段 3。 |
| Rc/Arc | 14 项：构造/析构、强弱引用转换、`try_clone` 与 `Clone` 路径分别记录；Arc 还测并发 steady-state 与端到端操作。 | Rc 使用 checked increment；Arc 使用原子比较交换循环。列为阶段 4，先在无 diagnostics 的运行中分辨 API 路径和竞争成本。 |
| Vec/String/LinkedList | 54 项：Vec 18、String 32、LinkedList 4，覆盖增长/预留、两种 payload、UTF-8 插删位置及链表首尾操作。 | Vec 尾插仍经通用插入路径；String 删除调用 `copy_within`；链表逐节点分配。列为阶段 5 定点复核。 |
| Box/Cow | 8 项：Box 的普通/超对齐/ZST 构造析构；Cow 的 borrowed read、首次拥有化和 owned read/write。 | 本轮首次加入完整配对覆盖；all-features 插桩结果不用于性能声明。 |

日志还含 28 条增长 profile、6 条 Heap profile、72 条 B-tree profile、2 条链表 occupancy 和 1 条 Slab/Classes allocator 敏感性记录。该数据用于确认采样、profile 输出和 workload 覆盖；在未插桩门槛数据可用前，不据这些比率决定生产算法。

## 3. 阶段与执行顺序

### 阶段 0：诊断、样本与覆盖

在改算法前先更新 benchmark harness 与 profile：

1. 保留配对样本、固定随机 seed、交替执行顺序、容量序列和分配统计。对不属于目标操作的准备数据、容器构造和结果校验放在计时区外；若 workload 测量的就是构造/销毁，则将该操作计入两边。std 与 allocx 使用相同输入、顺序、payload、迭代次数和析构工作。将纯预留容量操作与含增长操作分开；增长 workload 分列 allocx 默认 helper、确实实现完整 ranges 映射的 resize override、std 同能力 allocate/copy/deallocate shim 及 std native realloc。native realloc 不参与 1.05 判定。
2. 补充 B-tree 的 key/value 大小、`Ord` 成本、命中/未命中查询及不同插入/删除顺序；Heap 分开 reserved push、growing push 和 pop；VecDeque 增加两端 reserved push/pop、容量边界和多种环绕位置；Box/Cow 增加构造/销毁、borrowed 读取、owned 操作和首次拥有化。Rc/Arc 的 `Clone` 对照分开标注 fallible `try_clone` 与 panic-on-overflow `Clone`，不混为相同语义路径。
3. profile 至少记录比较数、B-tree split/borrow/merge、节点数与占用、请求字节、分配/释放次数、容量序列、元素移动估算、最大/保留内存。硬件可用时用独立计数运行记录 cycles、instructions、branch misses、cache misses；计数不可用时标为 unavailable，不用计时差代替这些指标。带硬件计数的运行只作诊断，不替代未插桩的计时门槛。计时粒度不足以区分候选时，延长批次或使用批量操作，不据量化后的相同 ns 值推断等价。
4. 采用现有采样策略：至少 30 组，最多 60 组；若 60 组后区间下界 > 1.05 则未达标，上界 ≤ 1.05 则达标，区间仍覆盖 1.05 则未决。中位数单独达标不足以通过。
5. 先用当前单机 `System` 路径复现原基线。另用 RFC 0004 的 `Slab`/`Classes` 做 allocator 敏感性 profile 时，单独报告 page/requested bytes、slot slack 和释放留存；因与 std 全局 allocator 路径不同，不把这些样本混入同能力 1.05 门槛。分别标注真实 resize override 与 helper fallback，禁止把 fallback 样本命名为 override。

Wrapped VecDeque 的 resize-override 对照必须按实际路径标注 helper fallback。Core `Release::try_resize` 是完整操作而非能力探测：真实资源错误不得通过捕获后重试来伪装成功；override 只有能保留完整 ranges 的 allocator 才算该操作的 override。

基准可通过 `--suites` 显式选择一个或多个 suite。例如 `--suites vec,bplus` 只运行 Vec 与 B+；可传入 `string,deque,linked-list,binary-heap,rc,arc,btree,bplus,box,cow,profile` 的任意组合，`--suites all` 运行全部。正式树性能测试使用 [统一 tree runner](../../scripts/bench-tree.py) 的 `--tree btree|bplus`，两种树分别只和 std 比较，不进行彼此配对。两种实现使用相同的 `--working-set small|full`、`--part standard|layout|all`、冻结工作集计划与 139 项 workload；`--samples`、`--items` 与 `--seed` 固定采样规模、数据集和随机序列。B+ 验收记录见 [B+ crate 计划](bplus-tree-crate.md#5-b-性能运行记录)，B-tree 记录见 [B-tree crate 实施方案](btree-crate.md#5-b-tree-性能运行记录)。

正式计时使用 `--features benchmark-collections`。B-tree 分裂、借位和合并计数由 `benchmark-diagnostics` 编译期开启，会在 allocx 结构变更处执行 atomic 更新；因此计时与结构 profile 必须分开运行。全 suite 计时不启用该 feature，结构计数用 `--features benchmark-collections,benchmark-diagnostics -- --suites profile` 单独采集。`--all-features` 用于验证，不用于性能门槛计时。

### 阶段 0 实施与验收记录

本轮完成：

- CLI 接受 `--suites vec,btree`、任意逗号组合、重复的 `--suite` 参数和 `--suites all`；`--samples`、`--items`、`--working-set` 与 `--seed` 控制采样、固定规模和 B+ 工作集，零种子也会产生固定的非零 xorshift 流。
- B-tree typed workload 记录 key/value 字节数，对 32 轮比较型 `Ord` 和宽 key/value 覆盖升序/随机插入、hit/miss lookup、顺序/随机删除。
- Harness 将小于 10 μs 的配对样本用相同次数重复测量，最多 512 次，输出每操作小数纳秒均值和批次数，避免把计时器量化到相同整数 ns 后误判；摘要按区间上界 ≤ 1.05、下界 > 1.05 或其余情况分别标记 `pass`、`fail`、`unresolved`。
- Cow 的 borrowed `str`/slice 读取增加了 std 与 allocx 的 allocation profile，并在任一路径申请内存时失败退出。现有 Box/Cow、Heap reserved/growing/pop、VecDeque 两端 reserved 操作/容量边界/多个环绕位置及 allocator profile 纳入全 suite smoke。
- Profile 输出容量序列、range 数估算、移动字节估算、分配/释放、请求字节、峰值/剩余内存、B-tree 比较和结构变更、节点请求和 occupancy 估算，以及 Slab/Classes requested bytes、slack 和 trim 留存。硬件计数标为 unavailable；smoke 数据不替代 `perf stat`。
- 用户提供的完整规模 `all` suite 运行包含 168 项配对摘要、5,070 组样本、28 条 native realloc 参考摘要和完整 diagnostics profile。全套 11 个 suite 均出现，B-tree 覆盖宽 key/value 与昂贵 `Ord`；Cow borrowed 的 std/allocx 字符串与 slice 四条 profile 均为 0 allocations。

验收命令：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --all-features -- -D warnings`、`cargo test --workspace`、`cargo test --workspace --all-features` 和 `cargo cop --all-targets --all-features --workspace` 均通过；Cargo Cop 为 0 errors、0 warnings、0 diagnostics。

用户提供的全规模日志已替换旧样本和旧汇总，覆盖验收通过；本轮没有重新运行 benchmark。因为该命令启用了 `benchmark-diagnostics`，它不提供未插桩的 1.05 门槛结果。阶段 0 的 harness、诊断与覆盖验收完成；正式性能比较须使用 `benchmark-collections` 且不启用 diagnostics，再依据结果进入阶段 1 算法候选判断。

### 阶段 1：B-tree 数据结构与节点路径

RFC 0003 §6 当前禁止 B+ tree，RFC 0000 §11 固定经典 B-tree 与 `t=8`。先修订这两处，开放 benchmark-only 候选空间，再实现原型；公共 API 不暴露 fanout 选项。首轮并列测经典 B-tree 的 `t=4/6/8/12` 与 B+ tree（内节点只保存分隔键、叶节点保存键值对并评估叶链接）。候选选取覆盖更小节点、更高扇出及不同叶/内节点布局；可加入其它结构候选，但须先列出预期成本和要验证的 workload。最终只固化一个默认表示，并写明节点不变量、split/underflow 算法、高度/栈界及空间代价。

实施与判断顺序：

1. 对每个候选布局量测 64 项小树、8192 项 cache-resident 和大于 LLC 的树；升序、逆序、随机插入，hit/miss lookup，顺序/随机删除都必须覆盖。对较宽 key/value 和更昂贵 `Ord` 复跑，记录 node count、request bytes、occupancy、元素移动、比较数、峰值/保留内存及硬件计数。
2. 节点搜索比较边界检查、短节点线性扫描、二分和混合策略。以所有顺序、命中/未命中、廉价/昂贵 `Ord` 的数据共同决定，不为单个 workload 选特化路径。当前 15-key 节点二分每层最多比较 4 次，不能仅以比较数量决定替代方案。
3. 去掉满节点规划中的 `SearchPath::duplicate()`：保留一份路径，以只读反向索引遍历规划 split，再消费原路径提交。split 所需的 sibling/root 必须按规划精确预留；分配失败时返还输入并保持树、root、len、height 不变。
4. 重写 split 和 underflow repair 的 slot 移动，减少重复 kind 分支、逐 slot accessor 和不必要的重叠复制。完成所有 `Ord` 比较和 allocator 请求后才开始 commit；commit 不调用 allocator、比较器、析构或用户回调。保留删除不分配、Map/Set 共用算法及 Set 的 ZST value 路径。
5. 并行测每节点分配的当前模式、RFC 0004 `Slab`/`Classes` allocator 敏感性路径和树内 page/slot pool 原型。后两者是不同 allocator/所有权模型，只作拆分成本与保留内存的诊断，不能代替 System 同能力门槛。若 pool 原型胜出，修订 RFC 0000 §11、RFC 0003 §6 及必要的 RFC 0004，定义分配域、slot 回收、失败原子性、空页 trim、树销毁和 retained bytes。

验收：BTreeMap/BTreeSet 现有全部 62 项 workload（Map 41、Set 21）的 95% 区间上界均 ≤1.05；新增 workload 达到相同判定后再纳入覆盖结论。报告每项及内存结果，不以比较数、allocation 数改善或整体几何均值替代逐项门槛。还须通过更新后 RFC 的结构、OOM 输入返还、`Ord` panic、迭代、析构、ZST 和高度边界检查。若候选未全部通过，标记具体未达标/未决项并继续迭代；不得以“总体更快”结案。

### 阶段 1 实施记录

- RFC 0000 §11 与 RFC 0003 §6.1 允许 benchmark-only 原型比较 `t=4/6/8/12`、B+ tree 与其他节点表示；生产默认仍是经典 `t=8`，公共 API 不暴露 fanout。改变默认表示前仍须以完整测量修订 RFC。
- 分裂规划通过 `SearchPath` 只读反向索引检查祖先，移除复制整条固定路径的 `duplicate()`；commit 继续消费原路径。新增用例验证反向读取次序与 pop 一致并且不越界。
- `t=8` 未插桩 30 样本 B-tree suite 已运行完成。大于 LLC workload 中，Map 升序插入区间为 1.313–1.337、逆序插入 2.018–2.082、随机插入 1.157–1.180、命中查找 1.422–1.429、顺序删除 2.558–2.613、随机删除 1.241–1.262；Set 顺序删除为 2.913–2.951、随机删除为 1.583–1.637。Map 大树未命中查找为 0.985–0.988；Set 大树未命中查找为 1.563–1.656。上述非 pass 项均超过 1.05 门槛。
- `t=6` 临时原型将高度/路径上界按 `2·t^h−1` 推导，B-tree 23 项全 feature 测试通过。相同未插桩基准已测 35 个 workload（每项 30 样本）后提前淘汰：32 fail、2 pass、1 unresolved；小树升序插入区间 2.985–3.080，cache 升序插入 1.531–1.566，大树升序插入 1.532–1.550、逆序插入 2.249–2.287、随机插入 1.254–1.272、命中查询 1.497–1.538。候选已回退为生产 `t=8`。
- `t=12` 同样使用通用高度界并通过 B-tree 23 项全 feature 测试；未插桩基准前 35 项（每项 30 样本）为 30 fail、3 unresolved、2 pass，随后提前淘汰。小树升序插入区间 2.390–2.464，cache 升序插入 1.568–1.589，大树升序插入 1.415–1.439、随机插入 1.095–1.118、命中查询 1.336–1.343；命中虽优于 `t=8`，仍未达 1.05。候选已回退为生产 `t=8`。
- 阶段 1 尚未验收：`t=4` 未完成性能测量；B+ tree/池化原型、split/underflow 搬移方案比较和完整候选报告仍待完成。`t=8`、`t=6`、`t=12` 已测 workload 中均有明显未达标项；不能由代码级测试或单个候选替代逐 workload 性能验收。

### 阶段 2：BinaryHeap 热路径

保留 fallible push API 和显式 allocator 约束，不预设必须保留 Vec 后端。先消除重复 reserve/容量检查与逐层 swap；若在同一存储路径上仍不达标，再比较专用 heap buffer（基于 Core `RawBuffer`）与 `Vec` 后端。专用存储若胜出，须修订 RFC 0003 §10，并按对 Vec/Core 契约的实际影响更新 RFC 0002 或 RFC 0001。

1. Push 先只读比较 `value` 与父项，确定目标索引；这一步不改 heap，也不申请空间。比较完成后只调用一次 `Vec::try_push`（或专用后端的等价 fallible append），由该入口处理唯一一次容量检查/增长。错误时取回输入；比较 panic 时 heap 的内容、长度和容量都未变。RFC 0003 当前允许 `try_push` 在比较 panic 前增长容量；比较优先会收紧此行为，先修订 RFC 明示新的 panic/容量语义。
2. 写入新尾项后，在不再调用用户代码的提交段内使用单个 hole：从尾槽取出新值，逐个将父项移入 hole，最后写入目标槽。该段不分配、不比较、不析构；不得使用 swap 逐层三次移动同一 value。严格覆盖 ZST 和所有 index 边界。
3. 当前 pop 已预先完成 `Ord` 比较，并用固定路径 scratch 进行 hole commit；比较现有“下降到底再定位 replacement 深度”的路径与“从根预先规划 replacement 落点”的路径。所有比较必须在缩短 Vec 或移动任何元素前完成，以保留比较 panic 时内容不变。记录每种 `Ord` 成本下的比较数、scratch 访问和移动量；不以比较次数单项限制可能更快的路径。
4. 不以未检查的容量/index 算术或隐藏全局分配换取速度。Push 的 OOM 与输入返还、pop 的最大项恰好移出一次、剩余元素各存活一次，以及比较 panic 下的内存安全须不变。

验收：现有 push growing 与 resize-override workload、新增 reserved push 和 pop workload 均按同能力门槛 ≤1.05。resize override 只适用于 push 的增长路径；pop 单独与同能力 std 路径比较。profile 区分增长成本和纯 sift 成本并报告比较/移动量，不能把 std native realloc 当作过关证据。

### 阶段 3：VecDeque 后端游标

首先将内部 `head + len` 表示改为 `head + tail + len`。`tail` 表示下一次 back push 的槽位；push_back/pop_back 直接写入或递减 tail 并用一次比较环绕，避免经 `slot_for(head, len)` 重算。任意容量继续作为第一候选。若仍未达标，再比较任意容量加游标、2 的幂容量加掩码，以及分块环形存储原型；RFC 0003 §8 当前保证任意容量且 RawBuffer 单块存储，改变这些约束前先修订 RFC，并量化最坏 slack、请求数、跨块访问和 OOM 边界。

提交新表示时固定以下不变量：空/容量为零时 head 与 tail 归零；非 ZST 且容量非零时 tail 等于逻辑尾后槽，满环时与 head 相等；pop 使 len 归零时 head/tail 一同归零；front 操作只移动 head；非 ZST 且 capacity>0 时，`make_contiguous` 后 head=0、tail=`len % capacity`；非 ZST 成功扩容把 circular ranges 归一为前缀后提交 head=0、tail=`len % capacity`。ZST 没有物理槽，head/tail 固定为 0，len 单独记录逻辑元素数；不得用 slot wrap 推导长度或额外访问存储。迭代、索引、插入和删除仍按逻辑顺序工作。

任意容量候选继续调用 Core circular `RawBuffer`，最多两个完整元素 range。成功后才提交 buffer/head/tail；失败时保留 pointer、request、capacity、head、tail、len 和次序。若改用掩码容量或分块存储，先按修订后的 RFC 重定义扩容映射和失败保证，并报告最坏 slack、请求字节与 OOM 边界。

验收：push/pop 两端、两端交替、reserved 操作、wrapped growth 默认 helper 与确实支持全部 ranges 的 override 变体均 ≤1.05；覆盖零容量、任意容量、环绕、满/空、扩容 OOM、ZST 和迭代交错。标准 baseline workload 的分类必须与操作一致：仅 push growth 有 resize 路径，pop 是不分配的纯操作。

### 阶段 4：Rc/Arc/Weak 计数路径

扩展基准，分别比较 std `Clone`、allocx `try_clone` 和启用 `panic-api` 后的 allocx `Clone`；明确标注这些路径在溢出时的错误/panic 语义不同，单独报告，不能把它们统称为完全等价 API。为 Rc 增加与 Arc 对称的 Clone 便利路径 workload；分开测 strong clone、weak clone、downgrade、upgrade、drop、单线程和 2–8 worker 并发场景。比较并发路径时单独标注线程启动/同步成本，加入预启动 worker 的稳态测量；报告吞吐与尾延迟，区分锁竞争和线程生命周期。

先判断常见路径成本来自 checked increment、CAS 重试、原子缓存行竞争、控制块布局还是 benchmark API 包装。可比较控制块布局与强/弱计数策略；Rc/Arc 计数不得回绕，禁止用溢出的 `fetch_add` 后再检查。保持 fallible API 的溢出定义；若 `panic-api` 常见 Clone 路径独立实现，必须保持溢出时 panic，且弱引用不能在 payload 开始析构后成功 upgrade。Arc 的 Acquire/Release 顺序、最后 strong 与 weak upgrade 竞争继续由 Loom 或等效模型覆盖。

验收：所有现有 Rc/Arc 单线程及并发 workload 95% 区间上界 ≤1.05；另用窄计数/注入上限覆盖 overflow 与竞争边界。若 CAS loop 是主要成本，按多个竞争强度记录重试分布和尾延迟，再评估是否需要破坏性 API/表示变更并修订 RFC；不得以放弃溢出检查或弱引用语义换取速度，也不得在没有证明时宣称重试次数有上界。

### 阶段 5：短序列定点优化与覆盖收口

1. Vec 在 `index == len` 时直接走 append 路径；尾部 remove 只缩短 len。当前通用 remove 对尾部也会调用长度为零的 copy；测量确认后去掉该路径。保留输入返还、每个元素 `Drop` 恰好一次和 OOM 原子性。
2. String 尾部 remove 直接 truncate，跳过零长度 `copy_within`；中间删除继续只搬一次后缀。若批量尾删仍有实测成本，新增 fallible range API 前先用 RFC 明确错误、字符边界与输入语义。
3. LinkedList 的当前基线已显示 push/clear 超过门槛。先用 benchmark profile 拆分 allocator、链接操作与节点释放成本；同时比较当前逐节点分配、RFC 0004 Slab/Classes 敏感性路径和 list 私有 node pool/chunk 原型。若私有池胜出，按 RFC 0003 §9 修订节点分配/回收契约，定义 pool owner、失败时返还 value、clear/unwind、析构、内存保留及精确 request 释放；不得跨 allocator 域转移节点。
4. Box/Cow 完成阶段 0 覆盖后，只针对明确未达标的路径优化。Box 分开测创建/销毁、ZST 和超对齐；Cow 分开测 borrowed 读取（必须不分配）、首次拥有化、owned 读写和拥有化 OOM（失败仍保持借用态）。对已有达标的 Vec/String 常见追加、deque 前端和共享指针构造保留回归样本。

验收：新增 Box/Cow 与短序列 workload 在统一采样规则下逐项达到 1.05；若有未达标或未决，明确保留并记录数据、候选和阻塞原因，不得因当前没有基线而默认通过或将阶段标为完成。

## 4. 跨阶段验收与文档

每阶段在相同 rustc、target、CPU affinity、输入规模、seed、allocator 路径和配对顺序下重跑完整 harness；本轮按用户指示以新日志替换旧基准，之后阶段再另存带日期的新日志。逐项列出样本数、中位数、MAD、95% 区间、路径语义、分配与内存数据、失败项；不以总平均值隐藏退步。单机测试结果不作跨平台保证。所有既有 workload 均须保留作为回归集；新增 workload 用于扩展覆盖，不能替换或稀释失败项。

实现阶段按变更执行正确性、故障注入、用户 `Ord`/`Clone`/`Drop` panic、ZST、超对齐、Miri、适用的 sanitizer、依赖边界、feature、`no-alloc-link` 和 unsafe review。每阶段的性能达标不代替安全和 API 验收；本方案不表示这些检查已经运行。

正式候选合入前同步更新：

- RFC 0003 的受影响决策、类型表示、失败/panic 语义、§15 性能要求及验收记录；性能结论引用当前 benchmark 报告并核对章节编号。
- RFC 0000 §11 的 B-tree 节点布局、fanout、搜索、split、删除与高度边界。
- 若更改 Vec 或 RawBuffer 的表示/公开契约，按实际影响更新 RFC 0002 §9 与 RFC 0001 Core contracts；仅改 BinaryHeap 内部实现时更新 RFC 0003 §10。
- 若碰到 `Release`/`RawBuffer` 契约，更新 RFC 0001 和 `docs/safety/core-allocation-contracts.md`；否则不改 Core 契约。
- `docs/benchmarks/collections-baseline.md` 及新原始日志：新增 workload、profile 口径、逐阶段结果和未决项。
- 若采用 Slab/Classes 作性能配方，更新 RFC 0004 的相关组合/性能文档；不能将该配方写成集合的隐式默认 allocator。

## 5. 参考

- [RFC 0003: Collections](../rfcs/RFC-0003-collections.md)，尤其 §4、§6、§8、§9、§10、§12–§16。
- [Collections benchmark baseline](../benchmarks/collections-baseline.md) 及[原始记录](../benchmarks/collections-baseline.log)。
- [RFC 0000: allocx](../rfcs/RFC-0000-allocx.md) §11：B-tree 节点布局与算法。
- [RFC 0001: Core](../rfcs/RFC-0001-core.md) 与 [Core allocation contracts](../safety/core-allocation-contracts.md)：精确 request、RawBuffer range resize 和失败原子性。
- [RFC 0002: Bootstrap](../rfcs/RFC-0002-bootstrap.md) §9：Vec 的表示、增长与失败原子性。
- [RFC 0004: Composition](../rfcs/RFC-0004-composition.md) §7–§8：Slab 与 size classes allocator 组合。
- 实现入口：`crates/allocx-btree/src/{node,search,ops,map}.rs`、`crates/allocx-binary-heap/src/lib.rs`、`crates/allocx-deque/src/vec_deque.rs`、`crates/allocx-{rc,arc}/src/lib.rs`、`crates/allocx-vec/src/lib.rs`、`crates/allocx-string/src/lib.rs`、`crates/allocx-{box,cow}/src/lib.rs`。
- 基准入口：`crates/allocx/benches/collections/{trees,sequences,heap_refs,profile}.rs` 与 `common.rs`。
