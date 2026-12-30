# 集合的恢复边界

> Vec、ThinVec 与 VecDeque 的逐项映射不再归类为 clone；它允许异类型、变换值与独立目标分配域。各自的普通 clone 继续使用原有的预留策略。

[哈希构造与续写示例](../status/allocx-hash.md)展示显式 builder 如何复用追加协议。

**IndexMap 实现说明（非新增通用义务）。** 有序哈希的可选严格 Serde seed、先准备再插入的 Entry、
区间 drain 与保留谓词的展开边界，见[组件状态](../status/allocx-indexmap.md#维护事务与顺序)。
默认编码仍按 rank 使用序列；不以这组扩展要求其它容器实现相同 API。

**构造与传输是两件事。** 可选 Serde 适配写出逻辑值，不写分配器或授权票。`DeserializeSeed` 消费调用方指定的目标资源；不提供容器本体的 `Deserialize`。默认 visitor 不因 `size_hint` 预留；真正收到的元素仍会消耗输入次数和资源。解码中途出错时临时容器析构，不交还部分集合或可重启的 decoder。分配拒绝只在此边界转成格式的错误，比较／散列／格式化回调可能自行分配、展开或产生副作用。嵌套自定义 owner 需在对应字段传另一枚 seed，见[可运行的嵌套示例](../../crates/allocx/tests/serde_collections.rs)。

### 可选 Serde 的线形（既有类型的格式不变）

线形以 Serde 数据模型为准，不规定某种格式的底层字节布局。下表均无容器本体的
`Deserialize`；读取必须选择目标域。限额约束实际输入项（含重复项）、位数、字节或深度，
不能限制用户载荷、格式本身的临时分配或外部副作用。未设置逻辑限额时仍可提供字节配额。
长度和 hint 均不是整批预留的授权。出错可释放暂存数据，不保证将输入游标或输出 sink 回滚。

| 值或显式视图 | 线形及往返承诺 |
| --- | --- |
| Box、ThinVec、Cow | Box 透明地传 Sized 载荷（编码可以变长）；ThinVec 传和 Vec 相同的元素序列。Cow 传借用视图，不传状态位，字符串/切片的 seed 总是在指定域新建 Owned。 |
| BitVec v1 | 三元组 `(1u8, bit_len:u64, seq<u8>)`。每字节低位在前；必须恰有 `bit_len.div_ceil(8)` 字节，末字节无效高位为零。与本机字长、字节序和多授权容量无关。 |
| BitVec 显式 v2 视图（[AX-1012 候选](../decisions/AX-1012-bitvec-stream-wire.md)） | 由调用方的恰长 scratch 生成 `(2u8, bit_len:u64, bytes)`；只在视图上选择此线形，不修改上行 v1 默认。新版受限 seed 读取两者；检查外层流结尾不是元组的职责。 |
| IndexMap / IndexSet | 按当前 rank 顺序传键值二元组序列 / 键序列。等价键占原 rank，Map 取后值；解码重选 builder。不是依赖字段顺序的 map 对象。 |
| RangeMap / RangeSet | 按起点升序传 `(start,end_exclusive,value)` / `(start,end_exclusive)`。不接受空、逆序、交叠或未经合并的相邻等值段；合法间隙保留，不做端点算术。 |
| Rc / Arc 的 `as_serde_value()` | 只编码载荷；每次读取新建一个强所有者，不保持共享、Weak、计数或环。Arc 仍要求目标支持指针宽原子操作。 |
| SlotMap 的 `values_snapshot_v1()` | `(1u8, seq<T>)`，目标重新签发键；不传槽、generation、空洞或内嵌于业务值的旧键。 |
| Forest 的 `snapshot_v1()` | `(1u8, seq<(depth:u32,value)>)`，保留根与同胞顺序。首条深度为 0，每步最多增加 1；拒绝非法跳层。 |
| Graph 的 `try_snapshot_in / try_snapshot_with` | `(1u8,directed:bool,seq<N>,seq<(src:u64,dst:u64,E)>)`。端点是本份文档的点序号。孤点、自环、平行边及端点角色保留；不保持遍历/邻接顺序。解码显式选择点、边与临时域；只接受目标方向与有效序号。拒绝序列访问器可见的图或边尾项；整个字节流是否耗尽由外层格式决定。 |

Forest 和 Graph 的节点身份只在各自实例中解释。不同实例即使碰巧生成数值相同的键，也
不构成所有权转移；需要跨文档引用时，请在 payload 中提供自己的业务 ID 与映射协议。
图导出从冻结的活点视图制作 O(V) 项索引，内部按槽序排序、比较完整键；额外计算最坏
O(V log V + E log V)，另外全槽扫描受历史点/边跨度影响。解码的序号表也只随实际点数增长。
各接口见对应[组件状态表](../status/README.md)；二进制用例见
[显式 schema 测试](../../crates/allocx/tests/serde_schema.rs)。

<a id="COLL-HANDLE"></a>
## 存储从哪来

显式 `_in` 入口用调用方交给它的句柄；持有一个借用句柄不会延长被借用对象的寿命。
拷贝到新分配器时，目标负责新存储，源仍负责旧存储。克隆一个句柄不构成同域证明。
块的归还遵守 [C5](../../crates/allocx-core/src/invariants.md#C5)。容器的逻辑长度、
可复用容量和实际占用是三个量；`len() == 0` 不意味着分配器已经收到块。

### 逐项映射的边界

`TryMapIn` 由 Vec、ThinVec、VecDeque 实现，目标族同源但元素、句柄可变。
`try_map_in` 使用 `ReservePolicy::known()`；`try_map_with_policy_in` 使用显式策略，
对实际目标布局与源逻辑长度重新签发。ThinVec 的字节上限包含块头。成功输出与源
等长，按逻辑顺序写入；绕回队列的下标是逻辑下标。映射 ZST 时仍须对每个活项调用回调，
空序列不调用回调。预留失败以 `MapBuildError::Reserve` 返回，从未调用回调。
预留成功后无外层再次签发，每个回调成功即提交一个活项；`Element { index, cause }`
表示用户回调失败（包括其内部的分配失败），已提交的目标活项由 owner 清理。
正常展开走既有 owner Drop；终止、清理再次 panic 不保证清理完毕。源的结构及归还票不改变，
但用户内可变状态、外部副作用以及回调自行选择的内域不在此保证内。
键变换还涉及相等、去重、顺序与身份；树、哈希、堆、图、森林、槽表均不借此 trait
承诺无重排／无丢项的序列映射。标准 clone 语义仍见 [Core 恢复表](core.md#CORE-RECOVERY)。

<a id="COLL-STREAM"></a>
## 从错误处继续，而不是重放整个输入

[Core 的恢复表](core.md#CORE-RECOVERY)规定谁持有失败项和尾流。集合实现只取一次
输入迭代器；`TryFromIterIn` 的部分结果已经包含替换、去重或堆序调整，不必逐元素
等于输入前缀。`Vec` 和 `String` 若按下界预留失败，`failed = None` 表示没有取首项；
若元素本身是可选值，`Some(None)` 则表示确实拒绝了一个空值，不能跳过。

SlotMap 从值流流式构造，不依据 size_hint 预留。拒绝项是实际的 T，不额外包 Option；
若 T 本身是 Option，返回 None 就是拒绝了一个空值。构造会签发新表内的键，不公开整批键清单，
不迁移旧身份，也不重写值内的旧键；需要键则逐项 `try_insert`。Forest 和 Graph 不从平坦值流
推断层级或边端点。

续写时，`TryExtend` 用已有实例和借入的迭代器。若先前发生可返回的错误，补足资源后
应先重试失败项（如有），再处理余项。不能把已提交的前缀重新喂给容器。
例如先成功替换键 `k`、随后插入 `j` 失败，恢复起点是 `j`，不是 `k`。
这不是整批回滚；显式整批转移另有契约。

<a id="COLL-ADAPTER"></a>
## 便利适配不改变分配策略

默认内容构造由 `TryDefaultIn` 表达：所有 NewIn 类型由 Core blanket 得到空构造，
Box/Rc/Arc 则先取得一次 T::default() 并走单值构造协议。无额外 feature；
`TryDefault` 只从该类型所选且具备 Default 的句柄构造，不为调用方选全局分配器。
HashMap/HashSet 的 NewIn 仅适用于未计量（Unmetered）且 S: BuildHasher + Default，
默认 builder 的种子策略仍由 S 决定；显式 builder/预算调用方式不变。
Rc/Arc 不因 TryDefaultIn 暴露控制块里的分配器，Weak 不提供默认构造。
Infallible 不表示用户定义的 A::default()、S::default() 或 T::default() 无分配或不会展开。

默认句柄入口要求调用方所选的句柄类型提供 `Default`。标准 `FromIterator` 不能接收
显式分配器；往已有实例 `Extend` 不要求分配器默认值。哈希构造的 builder 另见
[哈希选择](hash.md#HASH-IDENTITY)。开启 `panic-api` 才提供的便捷操作把相应的
可恢复错误转成 panic，不替换 fallible 入口，也不向调用者保证取回错误载荷。

**如何选入口（示例）**：`map.entry(k)` 与 `map.try_entry(k)` 走同一次准备；前者把失败转为
panic，后者保留恢复结果。图的 `link_or_panic` 还会对无效端点 panic；正常的过期键查询
仍可返回 `None`。需控制预算、取回拒绝项或继续输入时应选原 `try_*`，而非捕获 panic。
这些入口不另选分配器、种子或预留策略。不开便利开关也不阻止用户的比较或析构代码
自行 panic；终止模式不承诺展开清理。完整入口与开关见[门面状态](../status/allocx.md)。

<a id="COLL-UNWIND"></a>
## 错误、展开和遗忘分别处理

`Err` 的恢复承诺不覆盖迭代、比较、散列、克隆或析构回调中的 panic。
不得靠回调总能成功、比较结果一定相容，或迭代器准确报告长度来维持内存安全。
已经交出的值不得再由原槽析构。拥有型迭代器接管余项及相应的存储责任，正常提前
析构时清理未交付项；可变迭代不能重复交出同一元素的独占访问权。

外部副作用、已完成的预留和已提交的修改不会因为用户代码展开而自动撤销。
一次析构中断时，归还底层块不证明每个元素都已完成析构。遗忘可导致资源泄漏，
但不能使留在可见容器中的元素失效。具体范围与待核事项见
[集合与异常路径](../governance/open-issues.md)。

### SlotMap 的借用迭代与删除

单表内完整原始键包含槽号和非零世代。不透明键包装可自选，但转换结果必须重新过活槽与世代检查。
共享／可变借用迭代对尚未给出的活项计数，两端共用，长度及耗尽后的查询为常数步；中间空洞仍可能被扫描。
保留操作在回调期间保有当前值，实际删除先提交状态再析构；清空不丢失退休信息。
