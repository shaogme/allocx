# 变更审查：记下每次访问的依据

本页给出审查记录格式和可重复定位的字面索引。每个 `SAFE-*` 对应一组共用前提的实现，不是逐块签字，也不自动批准所在包。新增控制流、调用者、目标平台或宏展开都可能迫使一组拆成多份证明。

## 一次提交要回答的六个问题

把下表用于**每个独立的所有权交接**。没有覆盖的项记“未审”并写明阻断哪个结论，不用通过一次工作区测试代填。

| 记录项 | 可复核的问题 |
| --- | --- |
| 版本与对象 | commit、包、feature、目标、路径、符号、行号、适用的[不变量](../../crates/allocx-core/src/invariants.md)和下表入口。持有的是字节、值、节点、租约、票据还是等待槽？开始、最后访问、可能复用各在哪一步？ |
| 可信前提 | 调用者、实现者和平台各负责什么？从哪一笔仍活的原始分配派生指针？对齐、范围、长度、填充、ZST、空容量和溢出如何处理？不能依赖安全回调、相等地址、相同上游或用户一定运行析构来证明安全。 |
| 可见状态 | 列初始化前缀、唯一拥有边、头尾和映射。谁可以借用、读写或交换端点？同址改容前是否保存全部源表示，成功后是否切换请求？有无源、目标、目录或活载荷的非法重叠？ |
| 提交与故障 | 标出最后一次可失败动作与首个不可逆写入，列出正常结果、拒绝、部分完成、展开、遗忘、终止后的 owner。谁撤预留、析构、归还、隔离？重复回调、二次归还和无法确认效果分别如何处理？ |
| 并发与观察 | 列 Send/Sync 条件、锁序、重入、发布与接收、回调 ABI 和撤销证明。独占凭据是否跨代？读到的数字是单次捕获还是各自采样？父子、精度、截断、饱和与未采集如何区分？ |
| 验证与裁决 | 对照 rustdoc、局部 `SAFETY:`、安全页和[状态证据](../status/README.md)。记录命令、预期、实际、未覆盖项与负责人。源码、编译负例、模型、Miri、模拟与原生分列；不以非法访问或违反 unsafe 调用前提构造负例。 |

## 由包定位责任组

下表按 Cargo 包名列全；安全封装即使没有字面命中也要追到所用的下层边界。

| 入口 | 需联查的位置 |
| --- | --- |
| [allocx-core](core.md#SAFE-CORE)、[allocx](core.md#SAFE-FACADE)、[allocx-testkit](core.md#SAFE-TESTKIT) | Allocate、Release、InPlaceResize、Trim 及引用和域转发；BudgetHold、BudgetPort 转[账本](accounting.md#SAFE-QUOTA)。测试端点也要按真实请求归还。 |
| [allocx-source](engines.md#SAFE-SOURCE)、[allocx-buffer](engines.md#SAFE-BUFFER)、[allocx-index](engines.md#SAFE-INDEX) | ExtentSource、BoundedExtentSource、ReclaimFree、PurgeStep；索引不延长租期。 |
| [allocx-arena](engines.md#SAFE-ARENA)、[allocx-buddy](engines.md#SAFE-BUDDY)、[allocx-slab](engines.md#SAFE-SLAB) | 逐段退租、空闲链接和页前缀；两份 Region 各属本包内部。 |
| [allocx-vm](vm-numa.md#SAFE-VM)、[allocx-numa](vm-numa.md#SAFE-NUMA) | 内部 VmBackend、映射与放置的三个 ABI 块，确认前缀与失权。 |
| [allocx-classes](routes.md#SAFE-CLASSES)、[allocx-route](routes.md#SAFE-ROUTE)、[allocx-shard](routes.md#SAFE-SHARD) | 真实归还端、私有头、锁内摘录与锁外归还。 |
| [allocx-quota](accounting.md#SAFE-QUOTA)、[allocx-observe](accounting.md#SAFE-OBSERVE)、[allocx-stats](accounting.md#SAFE-STATS) | NoStageResize、整向量预占、共享门与读标记分别核对。 |
| [allocx-lock](synchronization.md#SAFE-LOCK)、[allocx-sync](synchronization.md#SAFE-SYNC) | 两个系统声明块，另查等待、唤醒和终止的内联汇编；宏生成适配器逐配置核查。 |
| [allocx-tls](contexts.md#SAFE-TLS)、[allocx-cache](contexts.md#SAFE-CACHE) | 三个声明块、两类各两个退出入口；原生撤销先于跨代复用。 |
| [allocx-vec](sequence.md#SAFE-VEC)、[allocx-string](sequence.md#SAFE-STRING)、[allocx-deque](sequence.md#SAFE-DEQUE)、[allocx-binary-heap](sequence.md#SAFE-BINARY-HEAP) | 有效区间、UTF-8、同域接链与索引置换。 |
| [allocx-box](owners.md#SAFE-BOX)、[allocx-cow](owners.md#SAFE-COW)、[allocx-rc](owners.md#SAFE-RC)、[allocx-arc](owners.md#SAFE-ARC) | 载荷、句柄与块的三种寿命；末票与升级。 |
| [allocx-btree](ordered.md#SAFE-BTREE)、[B+ 后端](ordered.md#SAFE-BPLUS)、[allocx-hash](hash.md#SAFE-HASH) | 拥有边、可变投影、槽号、索引与重建的两阶段提交。 |
| [allocx-indexmap](indexmap.md#SAFE-INDEXMAP) | 活 rank 与初始化控制、无回调提交、两同域活票及异常退出。 |
| [allocx-bench](#SAFE-BENCH) | 非生产工具：Linux 亲和性、显式宿主分配器。 |

## 每一个字面位置怎么查

在仓库根目录运行下段。输出依次为 **分组、仓库相对路径、行、列、类别**；按路径找到上面的包，再按符号核对所属控制流。`src` 是路径而非“生产”标签：含内嵌测试、测试替身、宏模板和两个工具包。另列测试（含负例）、基准及示例；不可用其 unsafe 代证正常路径。

```sh
python3 - <<'PY'
import collections, pathlib, re, subprocess
kinds = ("trait", "impl", "fn", "block", "ffi")
rx = re.compile(r'\bunsafe\s+(?:(trait)\b|(impl)\b|(?:extern\s+"[^"]+"\s+)?(fn)\b|(\{)|extern\s+"[^"]+"\s*(\{))')
counts = collections.defaultdict(collections.Counter)
paths = subprocess.check_output(["git", "ls-files", "-z", "--", "*.rs"]).decode().split("\0")
for name in sorted(filter(None, paths)):
    path = pathlib.Path(name)
    group = path.parts[2] if len(path.parts) > 3 and path.parts[0] == "crates" else path.parts[0]
    for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        for hit in rx.finditer(line.split("//", 1)[0]):
            kind = kinds[hit.lastindex - 1]
            counts[group][kind] += 1
            print(group, name, number, hit.start() + 1, kind, sep="\t")
for group, row in sorted(counts.items()):
    print("#", group, *(row[k] for k in kinds))
PY
git grep -nE 'asm!|extern "(C|system)" fn' -- 'crates/*/src/*.rs'
```

按 `344263e4065a6a0e951ebc31ab685a94476e7c8a` 对账（顺序与脚本相同）：

| 范围 | trait | impl | fn | 块 | ABI 声明块 |
| --- | ---: | ---: | ---: | ---: | ---: |
| src | 14 | 190 | 228 | 875 | 9 |
| tests | 0 | 131 | 78 | 501 | 1 |
| benches | 0 | 34 | 47 | 135 | 3 |
| examples | 0 | 2 | 1 | 2 | 0 |

索引读已跟踪文件的工作树内容。按行截去首个 `//` 后匹配，含函数指针签名；不展开宏、不按 cfg 消项、不识别所有字符串和跨行语法。14 个 trait 中有两处 Region 与一处 VmBackend 是内部边界，不能由关键字 `pub` 推出对外可实现。**1,316 个 src 命中是定位清单，不是 1,316 份新证明。** 这里按交接义务分组复核，未对所有宏展开、每个调用点的全部前提、测试中的每个替身或所有目标 ABI 独立签收。即使总数相同也要对比源码、调用关系和配置；待证项见[风险清单](../governance/open-issues.md)。

<a id="SAFE-BENCH"></a>
## 测量代码不取得额外权限

[绑核](../../crates/allocx-bench/src/lib.rs#L28-L104)只针对 Linux 调用线程，掩码保持对齐、注明字节数，设置后读回单核才算成功。回读失败不保证撤销先前设置。启用宿主分配器时，[HostSystem](../../crates/allocx-bench/src/lib.rs#L114-L133)只配对同一个 System 和精确布局，不能把这条工具路径当生产默认分配器。[TreeMeter](../../crates/allocx-bench/src/trees/meter.rs) 仅由树审计入口安装为全局分配器，拒绝注入只拦截显式候选请求，不拦截 std 的全局分配。

额外 ABI 边界分开查：[B+ 计数](../../crates/allocx-btree/benches/lookup/counters.rs#L75)、[锁测量](../../crates/allocx-lock/benches/native.rs#L28)、[VM 测量](../../crates/allocx-vm/benches/vm_recovery.rs#L21)和 [TLS fiber 测试](../../crates/allocx-tls/tests/local_key.rs#L27)。逐例检查缓冲与回调活期、错误码、线程及资源清理。终止测试进程不保证业务析构；通过[测量协议](../benchmarks/README.md)只说明相应轨迹与输出受检，不是全路径安全证明或性能达标。
