# 序列：同一字节被复制过，不代表有两个 owner

共同起点是 [RawBuffer 与初始化前缀](core.md#SAFE-CORE)。分配端点保有的是存储，而不是元素是否已初始化的事实。容器每次借出引用，都要从仍属自己的活槽集合中取。容量、迭代器提示、用户比较的结果都不是越界访问的依据。

<a id="SAFE-VEC"></a>
## Vec：从有效前缀切出另一段责任

[候选 Vec](../decisions/AX-1005-live-grants.md) 只有一个持票前缀；Growth 确定新请求，GrantPolicy 只限制本次新票的上限。请求元素数驱动几何增长，容量只计 g 能容纳的完整元素，len 才界定初始化范围。跨阶移动完整前缀，包括在请求之外已写入的值；精确预留只对新增授权截断余量。按值迭代连同端点和唯一票移交，在 Drop 前先移除活值责任；忘记借用游标不能再读尾部。空块与 ZST 没有授权，ZST 的析构按值计。

- [插入与取出](../../crates/allocx-vec/src/lib.rs)先查位置和余量。push 有空位直接写；满时拿回原值，尝试增长，再按新指针写。写成才增长度。同块尾移允许覆盖，跨独立块才用不交复制。移出时在无回调区交出值并撤销原槽归属。ZST 依赖非空对齐的占位指针和逻辑计数，不靠地址差。申请失败时未写入值仍有 owner。
- [范围操作](../../crates/allocx-vec/src/lib.rs)先查边界。`try_drain` 把保留的后缀旋到前缀，缩短父长度后才交出[尾部迭代器](../../crates/allocx-vec/src/range.rs)。双端先推进再读或析构，遗忘最多丢失尚未取出的移除项，不能影响幸存者或让双方同时拥有尾部。`try_exchange_range` 只让增长侧预留，成功后不再分配、比较或析构，按两端新长度提交。交换的是值，不是两个分配域的块。
- [克隆及映射](../../crates/allocx-vec/src/lib.rs)先按目标类型和源逻辑长度预留一次；逐次把已写的目标值计入唯一的 Prefix，成功直接返回整个目标。失败先析构已提交目标前缀，再还块。已预留的写入失败是内部不变量违背，不伪造普通预留错误。按项扩展却允许成功前缀保留，不能套用克隆的全成或全败。用户回调的外部副作用不随错误撤销。
- [普通 Drop](../../crates/allocx-core/src/prefix.rs) 与[消费迭代](../../crates/allocx-vec/src/lib.rs)都要在调用元素析构前取消该元素的再次清理资格；按值迭代把 backing 和端点一起交给新 owner，原向量不再处理。一次析构 panic 后，字段清理仍可归还 backing，但剩余值可能泄漏。

`try_shrink_request` 不增请求；`try_shrink_exact` 按活前缀字节重签，只有 r=g=该前缀时才可省略。即使“剩余槽位”为零，仍可能有不足一个元素的授权，或账上的 r 不足以容纳已写的值。增加的 Q 须先获得批准；拒绝仍可访问旧 g 内的全部活值。[组合反例](../../crates/allocx/tests/live_block_grant.rs) 检查了同一 4 KiB 根上 170 个三字元素和独立的 Q/E 账。
无复制转成 `ExactOnly` 要消耗全部 owner，只有无票或 g=r 时才允许；反向移交仍使用原始句柄，不额外签发。

核查 [ranges](../../crates/allocx-vec/tests/ranges.rs) 及[两个析构用例](../../crates/allocx-vec/tests/vec.rs#L476-L550)。在 `da24e653068566af1e054639124b410814bfefe0` 的严格 Miri 记录里，两个用例的断言成功，进程仍各报 24 B 未清资源：未析构项持有的 `Rc` 与向量 backing 是不同存储。这不是已证 UB。切换时，探针改为借用栈上的标志，同版严格来源 Miri 在不忽略泄漏的设置下 18 项通过。该修复仅消除测试持有的共享资源，不改变向量 panic 时其余元素可不析构的边界。

<a id="SAFE-STRING"></a>
## String：UTF-8 以已提交片段为界

[字符串表示](../../crates/allocx-string/src/lib.rs)的安全投影依赖私有字节前缀始终是有效 UTF-8。增长先预留再写入完整字符或切片；截断要停在字符边界。不得从剩余容量构造字符串引用。[格式化](../../crates/allocx-string/src/write_fmt.rs)只借用目标并记录初始字节数；每次接纳一个完整 `str`，失败时不接纳该片段。写入器锁存首个预留错误，后续片段继续拒绝，即使回调吞掉 `fmt::Error` 也优先报告该原因；没有预留错误时才按回调返回值判断格式化错误。

`appended_bytes` 是已追加字节数，不是重试位置。回调 panic 不重放也不撤销前缀；回调在内部吞掉且未对外报告的纯格式错误不能凭空识别。单次格式化携带本次签发策略；借入片段本身属于调用者，拒绝不会留下半个标量。核查[错误来源与多字节前缀](../../crates/allocx-string/tests/write_fmt.rs)。该保证依赖底层 Vec 的失败边界，不扩展到回调自己的输出。

<a id="SAFE-DEQUE"></a>
## VecDeque 与 LinkedList：移动逻辑槽和转交节点不是一回事

[环形序列](../../crates/allocx-deque/src/vec_deque.rs)只拥有从 head 开始的 len 个逻辑槽，映射为至多两个不相交活区。改容成功才采用新头；容量不变不意味着已经连续。[连续化](../../crates/allocx-deque/src/vec_deque.rs)按间隙与两段长度决定移动顺序，路径若覆盖空隙，只能把整个范围当成 `MaybeUninit`，不能借出全容量的 `T` 切片。最后归一 head，只在活前缀建引用。取出、双端迭代和析构逐次退役；空、满、ZST 不靠相同的物理下标区分。

`try_extend_from_slice_with` 先检查整个 `len + count`。需要续签时把旧 g 中的两段完整活槽映射至新 r；拒绝保原序、原头与原票。已有容量则保持 head，从逻辑尾至多两段复制，复制间无回调或可失败操作，全部写完才提交 len；ZST 只核验逻辑总数。核查[绕回与拒绝重试](../../crates/allocx-deque/tests/grant_policy.rs)。

逐项映射先用目标元素布局签发一块空环的容量，再沿源逻辑迭代顺序写入目标尾槽。
不触碰源 head 或旧票。内部尾提交要求已有空槽，ZST 仍增加逻辑长度。
回调拒绝或展开后，目标 Drop 仅拥有已提交的项；没有中间 Vec 或第二次外层分配。
核查 [map_in](../../crates/allocx-deque/tests/map_in.rs)。

[链表转接](../../crates/allocx-deque/src/linked_list.rs)直接改变节点归属，要求两表独占且节点分离。按以下链条复核：

1. [C5](../../crates/allocx-core/src/invariants.md#C5) → [不能让共享别名替换端点](synchronization.md#SAFE-SYNC) → [实际域锚](core.md#SAFE-CORE)。检查真实字段，不用用户回报的句柄、共用锁或账本代替。合法空范围可跳过运行时域比较，不免除类型约束。
2. [预检与连接](../../crates/allocx-deque/src/linked_list.rs)在读链前检查目标位置、源范围、长度、节点请求和非空转接的同根条件。失败时两表结构不动。定位源首尾两个间隙和目标间隙后才做第一次写；先闭合源，再接到目标，首尾缺邻更新对应表头，单节点也只改相应字段，最后提交长度。中间无申请、比较、析构或可返回错误。
3. 源不再拥有这些节点；接收方维持锚借用并按原请求逐个归还。删除先摘链再让用户析构，不能靠同域证明节点仍活。[线程界](../../crates/allocx-deque/src/linked_list.rs)另看元素、端点和迭代器借用种类，不能把可转移直接当作可共享。

核查 [transfer](../../crates/allocx-deque/tests/transfer.rs)、[迭代](../../crates/allocx-deque/tests/iterators.rs)、[域组合](../../crates/allocx/tests/domain.rs)。这些检查不替代第三方分配器跨域不交和同步证明。

<a id="SAFE-BINARY-HEAP"></a>
## 堆：在索引上失败，在值上提交

[批量并入](../../crates/allocx-binary-heap/src/lib.rs)依赖两个独占向量。检查总数和工作区，空批不触碰数据；非空先用有效索引初始化工作区，在只读元素上比较、交换索引，得到一个置换。即使比较不一致，索引仍来自原集合。比较展开或最后一次预留失败时两边仍各自拥有原值，工作区及用户内部可变副作用不回滚。

成功后经向量尾部拼接移交值，[按置换环搬动](../../crates/allocx-binary-heap/src/lib.rs)，不再比较；已处理位置还原为自身。单项操作先按本次策略预留，再比较上浮路径；之后只提交到已有空槽，不另外决定策略。逐项扩展的提交单位更小，不能据批量路径承诺容量始终不变。验证 [batch](../../crates/allocx-binary-heap/tests/batch.rs) 与 [heap](../../crates/allocx-binary-heap/tests/heap.rs)；不以堆序正确性代替前缀初始化或析构安全。

固定布局链表节点只在拥有节点的边保留精确令牌；遍历中的地址与反向链接没有第二次归还权。弹出和跨表交接要先取走唯一责任再移交。析构展开不承诺余链全析构。
