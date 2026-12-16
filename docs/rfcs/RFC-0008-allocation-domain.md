# RFC 0008：共享分配域与 LinkedList 节点转接

**决策（0.3.0）**：将完整的分配路径固定在一个 `Domain` 中。通过它借出的句柄可以证明同域。跨链表操作只转移已有节点的所有权，不搬动元素，不为节点增加标签，不注册全局 ID。先把可替换后端的通用锁与分配器锁拆开，再开放安全转接。

本 RFC 扩展 [RFC 0001 §6–7](RFC-0001-core.md) 和 [RFC 0003 §9](RFC-0003-collections.md)，修订 [RFC 0005 §6](RFC-0005-advanced.md) 的锁转发范围。性能与复测见历史基准（记录已移除；见[现行规范](../benchmarks/README.md)）。

## 1. 使用和迁移

门面启用 `deque`；下例的 `a` 可以是完整的借用管线，不要求 `Clone` 或 `'static`。

```rust
use allocx::{
    core::{Domain, Release},
    deque::LinkedList,
};

fn example(a: &dyn Release) {
    let root = Domain::new(a);
    let mut dst = LinkedList::new_in(root.handle());
    let mut src = LinkedList::new_in(root.handle());
    for x in ['A', 'D'] {
        assert!(dst.try_push_back(x).is_ok());
    }
    for x in ['X', 'B', 'C', 'Y'] {
        assert!(src.try_push_back(x).is_ok());
    }
    dst.try_splice_range(1, &mut src, 1..3).expect("shared root");
    assert!(dst.iter().copied().eq(['A', 'B', 'C', 'D']));
    assert!(src.iter().copied().eq(['X', 'Y']));
    dst.try_append(&mut src).expect("shared root");
    assert!(src.is_empty());
}
```

- 原有 `LinkedList::new_in(&pipeline)`、push、pop、clear 和深拷贝继续只要求原有能力。需要零拷贝转接时，在**建表前**为两表创建同一个根。没有给已持有节点的列表补发凭证或改绑 allocator 的入口。异域场景显式使用 `try_clone_in` 等重建操作，承担克隆和分配风险。
- 需要可变 guard 时继续用 `Mutex<T>`、`FairMutex<T>`。作为分配器时改用 `AllocMutex::new(a)` 或 `FairAllocMutex::new(a)`，feature 仍为叶 crate 的 `parking-mutex` 或门面的 `blocking-mutex`。不提供从共享通用锁借出分配端点的转换。
- 全工作区、依赖版本与外部夹具一并升级到 0.3.0；不承诺跨 Core 版本互认凭证。回退时应同步回退整个依赖图并停止使用新增 API。

## 2. Core：充分而非必要条件

`Domain<A: Release>` 私有持有 A 和一个非零尺寸的标记。构造为普通函数，不复制后端，不公开内部可变访问，不作为分配器。只有 `DomainRef<'d, A>` 通过共享引用调用同一个外层端点。它是一个指针，手写 Copy/Clone 不要求 A 可复制。所有操作都保留精确请求；完整转发 `try_resize` 及 ranges，不能绕过净增长预算、映射或统计。按 A 的能力转发 `Inspect` 与 `InPlaceResize`，不转发独占 `Trim`、reset。

`DomainMember: Release` 的封印与访问键在私有模块内。实现限于 `DomainRef` 和成员的 `&M`、`&mut M` 转发。可擦除成 `&dyn DomainMember`；擦除成 `&dyn Release` 则失去证明能力。也可先把后者放入一个新根再借出两个句柄。新套一层策略不会继承内层凭证。

`prove_same_domain(&dst, &src)` 比较两个**仍被借用**的标记薄指针，不比较字节值、后端地址、vtable、类型或相等性。两个独立根必有互不重叠的标记，即使后端是 ZST 或同一个引用。证据 `SameDomain` 借用这两个句柄、不公开标记，也不提供针对任意指针的安全释放函数。两端的借用在证据有效期间排除移动和地址复用。释放旧地址或重用栈槽不会延续旧证据。

成功证明意味着：按照 C5 保持活块、唯一所有权、无别名、原指针及当前精确请求时，任一端点均可对另一端的块执行 release 或完整 resize。**不保证 resize 成功**。成功 resize 后以新指针和新请求为准，即便地址相同；失败保持旧记录。失败证明只表示未证同域。安全容器必须从自身真实字段重新取得本次证据，不能信任传入的 token、`AllocatorAware` 等开放 trait 的回报或裸地址。

分片器也是一个完整归还域。需要跨集合证明时，先构造 `let domain = Domain::new(sharded);`，再分别向集合传入 `domain.handle()`。也可在维护前的借用区间锚定 `Domain::new(&sharded)`，结束所有相关借用后恢复独占 trim。若还有配额、统计或缓存，必须锚定最外层管线。两个直接借出的 lane 能正确归还彼此的块，却不自动成为 `DomainMember`；分别创建的两个锚点不因指向相同分片或拥有相同提示而相等。

## 3. 端点连续性审查

共享同一把锁并不足够。经 `&Mutex<A>` 得到的可变 guard 可以替换 A，互斥不能保障下次释放时仍是原分配域。因此两个通用锁都不再转发 `Allocate`、`Release` 及派生能力。分配器锁私有拥有对应通用锁，只开放构造和受控的能力调用；没有 guard、可写回调、可替换字段或通用锁别名。独占 `Trim` 只做原契约允许的回收。保持原平台、阻塞策略和 `A: Send` 边界。既有 `SpinLock` 的 lock 与 guard 都是私有的。

| 组合 | 必须维持的事实 |
| --- | --- |
| Arena、Scope、Buddy、Slab | 以一个具体端点为根。父子作用域不可互认；根不延长 scope，不绕过 reset、回收和活块条件。忘记容器并非释放。 |
| ByLayout、SizeClasses、Fallback | 锚定整个路由。固定规则、header、上游基址和请求仍由原路由解释。多后端构造的互不重叠义务不变。 |
| Quota、Stats、分片预算和原子统计 | 相同上游的不同账本、不同 lane 不能直接互认。锚定一个完整端点后，转接不作借记或贷记，最终释放恰好扣回一次。 |
| Cache、ThreadCache | 同域容器转接保持客户精确 request，不跳过原 cache。仅同代归还能缓存；跨 context 和迟到块由该 cache 重建原 class request 直还同一上游。不得混用实例、强制接管活跃表或据此允许异步取消。 |
| 共享别名、第三方实现 | `Stats::inner()`、`Cache::upstream()`、外部已有的 `&A` 仍是共享借用，不能用来为外层签发凭证。任何安全共享操作都不得破坏已有块或改变其释放路径；这仍是底层 unsafe 实现的义务，不是标记能检测的性质。 |

根和句柄使用自然 auto trait，未手写扩大线程能力。`A: Send + !Sync` 可以随拥有型根移动，不代表借用句柄可跨线程。跨线程持有句柄需要 `A: Sync`；链表和动态对象仍受实际 T、句柄及对象 auto trait 约束。

### 预算身份不是分配域证明

同一个 `Book`、同样的限额、相同槽号或同一内层 allocator 均不足以证明 C5。
跨 owner 交接须保存原始请求和原端点的退款责任；原登记的未决账不因当前线程、
分片、容器或 handle 改变而重新收取或提前退还。新 owner 若不能通过原域归还，
只能按现有复制协议重新申请，不能凭“共享额度”重接节点。静止迁移还须确认
全部在途票、缓存信用与隔离账；不能用新代端口消除旧代欠账。

## 4. 转接协议

`LinkedList<T, A: DomainMember>` 接受 `&mut LinkedList<T, B: DomainMember>`。双方元素类型相同，T 不要求 Clone。目标间隙 `at` 取原长度在内的区间，源使用半开区间；不是替换式、惰性的 `Vec::splice`。

| 操作 | 语义 | 定位工作量（n 为目标长度，m 为源长度） |
| --- | --- | --- |
| `try_append(src)` | 整表移至末尾 | O(1) |
| `try_splice(at, src)` | 整表移至间隙 | O(1 + min(at, n−at)) |
| `try_splice_range(at, src, start..end)` | 移动一段，保留其余节点 | 再加 O(min(start, m−start) + min(end, m−end)) |
| `CursorMut::try_splice(src)` | 整表移至游标间隙，游标停在移入段右侧 | 已定位后 O(1)，不重新查找 |

**预检**：先验证目标（`DestinationOutOfBounds`），再验证源区间（`InvalidSourceRange`）。合法空区间直接成功，不要求根相同。非空则检查长度相加（`CapacityOverflow`）、完整 `AllocRequest` 相等（`RequestMismatch`）、真实句柄同域（`DomainUnproven`），即使目标为空也不能例外。仅预检层接受长度和请求参数，不含任何节点指针。错误时不读写节点、不触碰分配器、锁、额度或统计。

**准备**：两次独占借用排除持有迭代器、元素引用或自转接。分离 allocator 与链首尾和长度字段。源的两个间隙为 `P | F`、`L | Q`，目标间隙为 `U | V`；从较近端定位，每步只读取一个链接。先取得所有边界和两个新长度，再组成不可复制的私有计划。T 为 ZST 时节点仍有两个链接，精确请求来自整个 `Node<T>`，而非 T、可用大小或缓存类别。

**提交**：消费计划，依次连接 P–Q、U–F、L–V，再写两份长度；缺左边更新 head，缺右边更新 tail。单节点 F=L 时写其不同字段。首写之后无可失败检查、分配、释放、用户回调、析构、索引或未检查的长度运算。每条内部边未变，边界互逆，空表两端均为空；原表不再遍历移走的节点。C3 保证活块互不重叠。C5 下接收表继续借用同一根，因此可在源表复用或先销毁后按原请求释放。提交为 O(1) 时间、O(1) 额外空间。

转接不析构 T。后续清理先摘节点再由 `NodeReleaseGuard` 释放。显式 `clear` 遇单个析构 panic，已摘节点不重试，余链有效；整表 Drop unwind 时剩余资源可能泄漏，不承诺双重 panic 回滚。树节点、哈希桶、RawBuffer 仍须独立证明布局、排序/哈希、初始化及所有权；本 RFC 不给这些结构开放转接。

### 4.1 独占间隙游标

`cursor_front_mut()` 和 `cursor_back_mut()` 分别定位到首节点之前和尾节点之后，空表两者相同。`cursor_at_mut(at)` 从较近端定位，允许 `at == len`，越界返回 `None`。`CursorMut` 独占借用链表，只保存相邻链接和左侧节点数 `index()`，不拥有节点或跨操作的同域凭证。忘记游标不影响链表完整性。

普通编辑只需 `A: Release`。每次 `move_next` 或 `move_prev` 越过一个节点，到端点返回 false，不环绕。`peek_next`、`peek_prev` 及相应的 `_mut` 只借用本次重借用期，不允许持有元素引用同时移动或拆链。`try_insert` 成功后游标位于新节点右侧，失败按 `PushError<T>` 返还元素且不改变位置。`remove_next` 和 `remove_prev` 先摘链，再移出元素并按精确请求释放节点；只有删除左邻才使索引减一。定位后的上述操作均只需常数次链接读写，不含分配器自身成本。

整链转接仍须两端均为 `DomainMember`。每次按 §4 对真实字段和整个源范围重新预检；合法空源即使异域也直接成功，其他错误保留两表和原游标。成功时以缓存的间隙为 U | V、源表首尾为 F 与 L，复用同一提交协议，游标变为 L | V。源表可立即复用或销毁。此能力仅限链表节点，不授予树、哈希表或 Vec 通用裸块转接权。
