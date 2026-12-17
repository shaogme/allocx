# 同步：一把锁、一个栈节点、两种生存期

<a id="SAFE-LOCK"></a>
## 通知结束不等于所有观察者都已离开

[锁接口](../spec/locking.md)的调用方维持锁对象与等待栈的有效期，不递归取得同一把锁，只由本次成功取得者配对解锁一次。持锁区的数据可见性、队列链接的可见性、等待线程自己的栈能否退出是三项不同责任。平台须允许等待、唤醒和无法恢复时终止整个进程。异步取消、强制销毁线程栈后让其他线程继续执行，均不在证明内。

### 两条排队路径

- [LIFO 争用入队](../../crates/allocx-lock/src/raw_mutex.rs#L77-L138)：`pin!` 固定本次 waiter。指针低位存锁状态；写好 `next` 后，成功的 Release CAS 才发布新头。失败不得解引用抢先弹走的旧头。[弹出](../../crates/allocx-lock/src/raw_mutex.rs#L141-L218)由持锁者 Acquire 观察，取后继，成功移头并清锁位后通知。获通知的线程仍要竞争，不能从被唤醒推断已获锁；新线程可能先取得。
- [FIFO 队列门](../../crates/allocx-lock/src/fifo_raw_mutex.rs#L44-L211)保护 head、tail 和尾链接。空队列的两端同空，非空的尾节点无后继；门内接链的次序才是排队顺序。释放有等待者时先摘头，最后一项同步清尾，持有权直接交出，不先开放抢锁。退出队列门才等待或通知。队列门不能替代等待者的栈固定，顺序也不保证每个线程被及时调度。

共同的[四态通知](../../crates/allocx-lock/src/parking.rs#L146-L198)：

| 时序 | 为什么此时还不能离栈 |
| --- | --- |
| 初始 0，等待方抢先把 0 改为 1 | 只有读到 1 才按期望值 1 等待；系统返回后再 Acquire 复查，不能把返回当作授予。 |
| 通知方交换为 2，旧值是 0 | 通知早于设防，不必系统唤醒。后到的设防失败，仍须等完成；2 不是最后一次访问。 |
| 同一交换，旧值是 1 | 可能已经等待，需完成唤醒；这期间节点仍属双方协议。后端不可恢复失败不得让等待者自行拆栈。 |
| 通知方以 Release 写 3 | 这是通知者最后一次触碰该槽。等待方 Acquire 读到 3 后，才满足双方的复用或返回条件。 |

**未闭合：LOCK-PROVENANCE。** 上一表只覆盖这一对等待者和通知者。LIFO 另有曾观察旧头但尚未成功发布的竞争者：保存后继和将锁位写回两条路径都需证明稍后的 CAS 不会把过期来源写回。`map_addr` 保留所给指针的来源，比较命中相同数值不证明该地址此时仍属同一对象。需要区分同一节点重排与离栈后另一代复用，先用仅含地址、代次及状态的模型复核，不能通过解引用疑似过期指针验证。现有标签往返、等待通知或普通互斥测试不能签收此项；这不是已验证的 UB，也不能直接归因给 FIFO。

### 不能恢复时不靠展开退队

[Windows 声明](../../crates/allocx-lock/src/raw_mutex_backend.rs#L84-L113)与[各平台等待和唤醒](../../crates/allocx-lock/src/raw_mutex_backend.rs#L242-L399)依赖稳定、对齐的 32 位事件、正确 ABI、寄存器约束和内存可见性。Linux/Android 只把认可的状态用于重查；Windows 的 `WakeByAddressSingle` 没有返回值，不能拿旧的 LastError 判失败。状态矛盾或不可恢复的等待错误走[终止实现](../../crates/allocx-lock/src/fatal.rs#L336-L375)，不是分配失败、超时或取消协议。策略安装与诊断不能在此引入用户展开；进程终止不负责执行析构。对照[平台模拟](../../crates/allocx-lock/src/parking.rs#L396-L463)和[终止用例](../../crates/allocx-sync/tests/fatal_policy.rs)，不能从替身 panic 推断真实平台可恢复。

<a id="SAFE-SYNC"></a>
## 同步包装：能借出可替换值，就不能代它归还

[带上限请求](../decisions/AX-1005-live-grants.md)只经不可替换的 SpinLock、ProfiledSpinLock、AllocMutex 与 FairAllocMutex。锁覆盖一次完整端点调用而非块生命周期；跨线程持有须另证句柄、元素的线程条件及用户发布同步。能交出可替换 guard 的锁不能替代这些端点。

[MutexGuard 与 Mutex](../../crates/allocx-sync/src/mutex.rs#L76-L159)将一次获取与受保护的 `UnsafeCell` 借用配对，释放同一把锁。移动或共享锁要求内部值可转移；guard 不跨线程转交，分享其引用另要求内部值可共享。`FairMutex` 的队列不同，不能放宽别名证明。正常栈展开会运行 guard，安全调用者仍可遗忘它；不能依赖 Drop 必达来保护内存，也不能承诺重入、遗忘或外部锁环仍能进展。原始调用方义务与安全封装对这些情况的完整活性论证分开审查。

通用锁允许通过共享入口取得可变 guard，内部端点可能被整个替换。即使互斥正确也不能从它推得 [C5](../../crates/allocx-core/src/invariants.md#C5)。[分配适配器](../../crates/allocx-sync/src/mutex.rs#L204-L278)与 [SpinLock](../../crates/allocx-sync/src/spin.rs#L45-L125) 把守卫留在内部；对外组合先固定端点再[锚定](core.md#SAFE-CORE)，只有合法的独占访问才可做维护。自旋取得与释放按 Acquire / Release 交接，有条件的 `Trim` 不转化为任意借用句柄的能力。

统一 `try_resize` 一次持锁进入内层；显式复制 helper 可以在申请和归还时两次进锁，中间依赖唯一所有者持有两个不相交的块。两者不能共用“一次持锁”的证明。下游、诊断与清理路径均要遵守同一锁序；加计数的包装不能让读数决定授予。见 [mutex](../../crates/allocx-sync/tests/mutex.rs)、[spin](../../crates/allocx-sync/tests/spin.rs)。依赖 LIFO 的包装仍继承上面的未决项。
