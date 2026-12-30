# 上下文：能找到登记，不等于能接管其中的表

[系统边界](../status/allocx-sys.md)只管理 ABI 调用形状。键发布、回调参数可消费性和恰好一次析构是上层义务。

<a id="SAFE-TLS"></a>
## 两种原生回调必须分开复核

[平台接口](../../crates/allocx-sys/src/tls.rs)依赖 pthread 键值的实际 ABI（Linux 与 Android 的有符号性不同）及 Windows FLS 的空值和错误查询规则。需要稳定的静态描述符、已发布的原生键和在最后一次通知前不卸载的回调代码。[NativeKey](../../crates/allocx-tls/src/platform.rs) 只共享键的注册和发布：注册者先存索引再 Release 发布，读取方 Acquire 确认就绪后才读索引，失败回空态，已中毒则只保留清理路径。并发初始化时 LocalKey 的常规入口等待，非初始化查询返回 NotInitialized，静态绑定则拒绝重入。退出策略和析构回调不共享；普通线程身份不唯一标识 fiber。禁止从信号中重入、异步取消和跨 ABI 展开。

| 入口 | 值和活期 | 失败及最后一次访问 |
| --- | --- | --- |
| [LocalKey](../../crates/allocx-tls/src/lib.rs) | 状态块来自显式可共享的长期端点，值可转移。键可共享不等于暴露共享的 `T`；按当前上下文及 `in_use` 独占借出，不让借用逃逸。 | 初始化和访问防重入。回调展开撤销访问权，不回滚对已发布值的写。若可能已写入原生槽，先排除槽仍指向该块；不确定则隔离，不把坏键当未命中。 |
| [动态清理](../../crates/allocx-tls/src/lib.rs) | 原生销毁参数来自同键发布；清槽、设置哨兵并独占清理。只有已初始化的值能析构，按预先取出的完整状态请求还块。 | 清除失败或无法独占时不能猜测释放；错误可令键中毒。Windows FLS 回调只消费传入的记录。仅在当前槽精确匹配这份仍存活的记录时才安装防重入标记，并保持到分配器归还操作返回；不能改写删除者的另一份绑定或用线程身份猜测归属。不确定或保护安装失败时隔离，不归还仍可被观察的状态。原生 Windows 证据与宿主上的交叉检查分列。 |
| [StaticBindingKey](../../crates/allocx-tls/src/binding.rs) | 非零大小、进程期稳定的对象，空槽才可绑定，取值先排除空指针和标记。对象自行同步，静态引用不授予独占。 | 存储报错可能发生在写入后。显式解绑必须匹配对象并成功写入撤销标记，最后只能清自己的标记。 |
| [静态退出](../../crates/allocx-tls/src/binding.rs) | pthread 路径若能取得所属键，先确认槽空且写入 EXITING，再通知；Windows FLS 只用传入对象，不改删除者的槽。 | 不能建立保护则宁可跳过；不提供键的实现须自行排除重登。通知结束后不得再访问已经交出去的旧代状态。 |

[原生测试入口](../../crates/allocx-tls/tests/local_key.rs)与[状态表](../status/allocx-tls.md)区分动态和静态路径。不能把静态 FLS 的结论借给通用键；线程 join、一次空读或超时不足以证明所有原生回调均已撤销。

<a id="SAFE-CACHE"></a>
## 客户交还、缓存持有、上下文退休是三个动作

普通 [Cache](../../crates/allocx-cache/src/lib.rs#L221-L357) 用不可变类表复算上游请求，先取走一个空闲槽中的块再交付；释放时仅在有位置时留存，其余按规范化请求归还。移动变更守住客户的映射，原地路径分别翻译新旧请求。独占清理只退已缓存的整块，不碰客户持有的值。`Send` 的条件不使内部表可以共享写。

[ThreadCacheStorage](../../crates/allocx-cache/src/thread_cache.rs#L98-L188) 的 `CacheConfig` 将类表、可选预算和策略集中校验。先为整张登记表与静态存储取得所需元数据预留，再争取一次初始化和独占租用，只有取得发布权的路径写 `MaybeUninit`，读者 Acquire 确认就绪后才借用。租用失败不暴露部分值；成功后固定费用不会随一次退休撤销。多线程共享静态上游不允许替换释放端点。实例就绪与下表的槽 READY 不是同一权限。

### 一代本地表的交接

1. [登记和进入](../../crates/allocx-cache/src/thread_cache/registry.rs#L361-L414)同时核实例、槽、代次与阶段。只有从 ACTIVE 成功取得 BUSY 的路径能操作内部本地表，其他访问不得用标签绕过。登记代次不回绕；耗尽停用。申请和释放不自动登记。
2. [显式与原生退休](../../crates/allocx-cache/src/thread_cache/registry.rs#L416-L454)争同一 CLOSING。显式路径先可靠撤销绑定，失败隔离；原生路径只接受这一代的最终通知。同步清理进 DRAINING，全退才回收，不一致隔离。末次清标记失败不让旧绑定重新生效。
3. [可选托管](../../crates/allocx-cache/src/thread_cache/registry.rs#L455-L548)只接收明确交接的 READY，维护方 CAS 取得 CLAIMED 才能触碰表。槽检查、类数、块数分别受预算约束，实际还上游可以等待。处理完成才换代；损坏隔离，健康未完的工作由 Drop 再发布 READY。遗忘工作票不能授权第二个接管者。交接本身不退款。

### 块不随旧表一起死亡

[前缀与类布局](../../crates/allocx-cache/src/thread_cache/class.rs#L37-L156)检查整块大小、头与 payload 对齐，客户指针由真基址派生。[归还路径](../../crates/allocx-cache/src/thread_cache/retention.rs#L369-L516)按客户的精确请求定位和校验前缀，核对 LIVE 再撤销客户持有；同一实例同一代且独占时才可转 CACHED，重发前恢复当代 LIVE。退役不碰活块。异代、旁路、无槽或无法进入时按原完整请求直还上游，不向旧 owner 投递；未匹配类的请求按原样透传。损坏时不猜测释放。

[额度](../../crates/allocx-cache/src/thread_cache/budget.rs#L144-L279)先取类再取总额，失败撤回未配对部分；空信用也占保留量。未配置与显式零上限不同。预取先保障主块，额外失败保留成功前缀，展开须守护未交付的主块。归还在途仍占账，上游返回后才退，先总额后对应类。[前缀元数据](../../crates/allocx-cache/src/thread_cache/retention.rs#L143-L155)另有存续期，不能与整块相加当物理峰值。

核查 [thread_cache](../../crates/allocx-cache/tests/thread_cache.rs)、[retention](../../crates/allocx-cache/tests/retention.rs) 与[协作约束](../spec/tls-cache.md#CACHE-DRAIN)。水位或回收代次只发信号，不能远读本地表。空闲、失联或跳过析构的上下文可能永久占槽；不以线程 ID、超时或缓存统计抢占。退出时调用上游还依赖宿主允许该操作以及[锁顺序](synchronization.md#SAFE-SYNC)，不承诺限时完成。
