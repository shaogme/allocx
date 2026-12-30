# allocx-cache：普通定长表和显式登记的线程缓存

生产包，`no_std`，可直接依赖。生产依赖 `allocx-core` 和特定目标上的可选 `allocx-tls`，默认特性为空。清单未禁止发布，不说明已发布或已验证归档。以下路径相对 `allocx_cache::`。见[类表、预算与交接契约](../spec/tls-cache.md)。

**配置**：D 为普通接口，不要求线程特性。F 为 `thread-local` 加指针原子与 Linux x86_64 / aarch64、Android aarch64、Windows x86_64 之一，并满足 [TLS 的 libc、Windows API 与原子要求](allocx-tls.md)。M 为 F 加 `managed-retire`；X 为 F 加 `inspect-ext`。门面 `cache` 导出 `allocx::cache`，`thread-cache` 开启 F 的依赖，`managed-retire` 递进启用，`inspect-ext` 只弱转发。单开门面 `tls` 不提供缓存。普通表可用不代表能登记。

**类型**：普通 `Cache<A,C,B>` 的 A: Release，B 为每类槽数。`ThreadCache<A,C,S,P=Unmetered,E=NoClassEvents>` 与 `ThreadCacheStorage` 同参，A: Release + Sync + 'static；`OwnerRegistry<A,C,S,N,P=Unmetered>` 才有 N。C 为类数，S 为每上下文每类可容纳的块与空信用之和上限，N 为登记槽数。表内“实例”指 ThreadCache，“存储”指 ThreadCacheStorage。

## 操作与配置

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| D01 | `CacheClass::{try_new,request}`、`CacheClassError` | D | 非零有效布局，普通类请求不加线程缓存前缀 | present | exported | unspecified | plain | CACHE-CLASS | SAFE-CACHE |
| D02 | `Cache::try_new_in`、`CacheInitError::{error,into_upstream}`、`CacheTableError` | D | 类表按 (size,align) 严格递增，重复或逆序失败，可取回上游 | present | exported | unspecified | plain | CACHE-LOCAL | SAFE-CACHE |
| D03 | `Cache::{upstream,cached_blocks}` | D | 借上游或读留存块数；不授予同域资格。A: Send 才 Send；Cell 使其非 Sync | present | exported | unspecified | plain | CACHE-LOCAL | SAFE-CACHE |
| D04 | `Cache: Allocate` | D | 首个覆盖大小和对齐的类；取走命中槽或申请类块，未分类透传，失败无新客户块 | present | exported | unspecified | plain,plainOp,plainTest | CACHE-CLASS,CACHE-LOCAL | SAFE-CACHE |
| D05 | `Cache: Release` | D | unsafe；匹配且未满则留存，否则按实际请求归还原 A；不处理业务值 | present | exported | unspecified | plainOp,plainTest | CACHE-LOCAL,C5 | SAFE-CACHE |
| D06 | `Cache::try_resize` | D | 继承默认移动路径，客户边界按新旧请求分别映射，失败保留旧块 | present | exported | unspecified | plainOp,core,plainTest | CACHE-LOCAL,C8 | SAFE-CACHE |
| D07 | `Cache: InPlaceResize` | D，A: InPlaceResize | 旧、新请求分别规范化再转发，成功仍为原址 | present | exported | unspecified | plainOp | CACHE-LOCAL,C8 | SAFE-CACHE |
| D08 | `Cache: Trim` | D | 独占，仅退缓存整块，可超过目标；损坏报告已完成部分，不要求或转调 A: Trim | present | exported | unspecified | plainMaint,plainTest | CACHE-LOCAL,C9 | SAFE-CACHE |
| D09 | `Cache: Drop` | D | 仅按各类请求归还剩余缓存，不替客户析构 | present | exported | unspecified | plainMaint | CACHE-LOCAL,C6 | SAFE-CACHE |
| D10 | `Cache: Inspect` | D，A: Inspect | 留存、分级块数、命中、未命中及上游子树，固定缓冲可截断 | present | exported | unspecified | plainMaint | CACHE-OBSERVE | SAFE-CACHE |
| F01 | `ThreadCacheClass::{try_new,request,storage_request}`、`ThreadCacheClassError`、`ThreadCacheTableError` | F | payload 与含头的存储布局分开；无效布局、前缀溢出、乱序、保留上界溢出分别拒绝 | present | exported | unspecified | class,init,layout | CACHE-CLASS,CACHE-INIT | SAFE-CACHE |
| F02 | `CacheConfig<C>` | F | 三个公开字段 classes、budget、policy；budget 是可选 CacheBudget，不等于元数据端口 | present | exported | unspecified | config,val | CACHE-INIT | SAFE-CACHE |
| F03 | `CacheBudget::new`、`block_bytes/class_bytes/low_bytes/high_bytes` | F | 构造候选值；四个私有字段经同名只读方法访问，class_bytes 借数组。初始化时才校验水位 | present | exported | unspecified | policy,init,candidate | CACHE-BUDGET | SAFE-CACHE |
| F04 | `CachePolicy::default`、`credit_batch/refill/flush_batch` 和 `with_credit_batch/with_refill/with_flush_batch` | F | 三个私有值默认 1、0、8；构造器按值返回新策略，信用、清理批次不能为零，预取可关 | present | exported | unspecified | policy,candidate | CACHE-BUDGET,CACHE-DRAIN | SAFE-CACHE |
| F05 | `CachePolicy::{managed,with_managed}` | M | 默认 false，编入不等于实例已授权交接 | present | exported | unspecified | policy,candidate,handoff | CACHE-HANDOFF | SAFE-CACHE |
| F06 | `CacheMetadata`、存储的 `metadata_bytes::<N>` | F | `P: BudgetPort<Metadata> + Send + Sync + 'static` 自动满足；固定收费为存储与整张登记表大小之和，含 E，不含块前缀 | present | exported | unspecified | policy,config | CACHE-INIT | SAFE-CACHE |
| F07 | `OwnerRegistry::{new,default}` | F | 固定槽，Sync、非 Send；一次租用，不建键、不向上游申请 | present | exported | unspecified | regType,val | CACHE-INIT | SAFE-CACHE |
| F08 | 存储 `new/default/get` | F | 静态空存储；未就绪含初始化中，get 立即返回 None，不创建键；发布后取共享静态引用 | present | exported | unspecified | config,init,val | CACHE-INIT | SAFE-CACHE |
| F09 | 存储 `try_init_in(upstream, registry, config)` | F，P=Unmetered | 显式静态上游与登记表；转交 Unmetered，不计元数据，仍可启用留存预算 | present | exported | unspecified | construct,init,thread,val,arm,win,gnu | CACHE-INIT | SAFE-CACHE |
| F10 | 存储 `try_init_budgeted(upstream, registry, config, metadata)`、`ThreadCacheInitError` | F | 按值移入 P，错误不携回。先验证、预留再争初始化和租约；分别有 InvalidCapacity、InvalidPolicy、InvalidTable、Metadata、AlreadyInitialized、AlreadyLeased | present | exported | unspecified | config,init,regType,val | CACHE-INIT | SAFE-CACHE |
| F11 | 实例 `try_register_current_thread`、`Registration`、`ContextError` | F | 重复登记返回原 tag、created=false。Busy、Full、全部 Exhausted、Quarantined、Tls 分开；登记不取客户块 | present | exported | unspecified | ops,reg,errors,late | CACHE-REGISTER | SAFE-CACHE |
| F12 | 实例 `Allocate::try_allocate` | F | 取不到本地资格仍可旁路；匹配类仍带前缀、申请完整存储。元数据和主申请可失败，额外补货受守卫保护 | present | exported | unspecified | traits,serve,layout,speculation | CACHE-RETURN,CACHE-BUDGET | SAFE-CACHE |
| F13 | 实例 `Release::release` | F | unsafe；不建键。仅同代有资格留块；其他直还原 A。活块的头部校验失败不猜测释放，缓存头坏则隔离 | present | exported | unspecified | traits,serve,ret,cross,late | CACHE-RETURN,C5 | SAFE-CACHE |
| F14 | 实例 `Release::try_resize` | F | 默认移动路径；未取得替换块保旧，迟到释放仍按旧类归还 | present | exported | unspecified | traits,core,late | CACHE-RETURN,C8 | SAFE-CACHE |
| F15 | 实例 `cached_blocks_current_thread` | F | 不可访问也可为 0，不是清空证据 | present | exported | unspecified | ops | CACHE-OBSERVE | SAFE-CACHE |
| F16 | 实例 `try_flush_current_thread` | F | 同步清空当前块和空信用，不注销；不完整可报 Quarantined，已完成部分不回滚 | present | exported | unspecified | ops,drain,layout | CACHE-DRAIN | SAFE-CACHE |
| F17 | 实例 `flush_current_thread` | F | 便捷返回实还块数，错误折为 0，不能据此判定成功 | present | exported | unspecified | ops | CACHE-DRAIN | SAFE-CACHE |
| F18 | 实例 `request_reclaim` | F | 发出独立人工代次，不要求登记，也不直接检查其他表 | present | exported | unspecified | ops,ledger,pressure | CACHE-DRAIN | SAFE-CACHE |
| F19 | 实例 `poll_current_thread(WorkBudget)`、`DrainReport` | F | 类与实还块两种上限；无新代次和压力时可能无工作。分列 blocks、bytes、credit_bytes、complete | present | exported | unspecified | ops,drain,pressure | CACHE-DRAIN | SAFE-CACHE |
| F20 | 实例 `prefill_current_thread(index, limit)` | F | 越界 InvalidClass；仅用剩余槽，额外额度或申请失败返回成功前缀，不挪用已有空信用 | present | exported | unspecified | ops,ret,speculation | CACHE-BUDGET | SAFE-CACHE |
| F21 | 实例 `retire_current_thread` | F | 先撤销绑定，再同步清表；未绑定 AlreadyDetached，末尾清标记失败 Detached 不复活旧代。客户块不动 | present | exported | unspecified | ops,close,late,model | CACHE-RETIRE | SAFE-CACHE |
| F22 | 登记槽 `StaticBinding::on_exit` | F | 私有绑定；仅竞争 Active，不抢 Busy；正常退出同步退还，不自动委派给托管扫描 | present | not-exported | n/a | regType,close,cross,model | CACHE-RETIRE,TLS-EXIT | SAFE-CACHE |
| M01 | 实例 `handoff_current_thread` | M，实例 managed=true | 显式撤销后发布 Ready；尚未清表。末尾 Detached 也可能已转交 | present | exported | unspecified | managed,close,handoff | CACHE-HANDOFF | SAFE-CACHE |
| M02 | 实例 `reap_retired(ReapBudget)`、`ReapScan` | M，实例 managed=true | 检查至多 min(slots,N) 个控制字，任一预算零不扫；至多一份 work，不调用 A | present | exported | unspecified | managed,reap,handoff,model | CACHE-HANDOFF | SAFE-CACHE |
| M03 | `RetiredWork::finish` | M，取得工作 | 按值持独占资格，可阻塞上游。未完健康表可再领；损坏隔离；完整才换代 | present | exported | unspecified | reap,handoff,model | CACHE-HANDOFF,CACHE-DRAIN | SAFE-CACHE |
| M04 | `RetiredWork: Drop` | M，取得工作 | 未完成票丢弃重发，遗忘则停在 Claimed，不得按超时再发 | present | exported | unspecified | reap,handoff,model | CACHE-HANDOFF | SAFE-CACHE |
| M05 | 实例交接与扫描 | M，实例 managed=false | 方法仍可调用，返回 Disabled，不交出表 | present | exported | unspecified | close,reap,policy | CACHE-HANDOFF | SAFE-CACHE |
| V01 | 实例 `snapshot`、`CacheSnapshot<C>` | F | 不要求 A: Inspect；独立读数，含在途、压力、隔离和饱和。未设预算 charged_bytes=None | present | exported | unspecified | ops,counters,pressure | CACHE-OBSERVE | SAFE-CACHE |
| V02 | 实例 `Inspect` | F，A: Inspect | 固定缓冲写本层及上游树，截断不触发回收 | present | exported | unspecified | traits,counters,cross | CACHE-OBSERVE | SAFE-CACHE |
| V03 | `ClassInstrumentation<C>`、`NoClassEvents` | F | 密封；默认无各类事件存储，非外部回调 | present | exported | unspecified | events | CACHE-OBSERVE | SAFE-CACHE |
| V04 | `ClassEvents<C>`、`diag` | X | 显式选择 E 才采七类事件；仅开 X 不改变默认 E。指标描述符与计数策略分开 | present | exported | experimental | events,cross | CACHE-OBSERVE | SAFE-CACHE |
| B01 | `Allocate::try_allocate_zeroed`、引用转发、`InspectableRelease` | 两种缓存满足相应能力 | 由 Core 提供；共享引用不提升为独占维护，也不授予跨域转接 | present | exported | unspecified | core,blanket | CACHE-RETURN,C5 | SAFE-CACHE |
| N01 | 线程缓存类型 | 未启用 thread-local | 普通缓存仍可用，inspect-ext 不补 F | present | not-exported | n/a | root,thumb | CACHE-INIT | SAFE-CACHE |
| N02 | `allocx_cache` | 启用 thread-local 但不满足目标限制 | 明确拒绝，非无声退回普通缓存 | present | compile-error | n/a | root,reject | CACHE-INIT | SAFE-CACHE |
| N03 | 托管方法、策略开关、`ReapBudget/ReapScan/RetiredWork` | F 无 managed-retire | 未导出或未编入，不等同 Disabled | present | not-exported | n/a | root,managed,policy,thread | CACHE-HANDOFF | SAFE-CACHE |
| N04 | `ClassEvents` 和 `diag` | F 无 inspect-ext | 不可导入，仍有 NoClassEvents 与基础快照 | present | not-exported | n/a | root,events,thread | CACHE-OBSERVE | SAFE-CACHE |
| N05 | `ThreadCache: Trim / InPlaceResize` | F | 没有全实例强制清理或原地换类能力，不随上游透传 | absent | not-exported | n/a | traits,ops | CACHE-RETURN,CACHE-DRAIN | n/a |
| N06 | `remote-free` 与旧远端入队接口 | 所有配置 | 已撤出，没有同名兼容 feature。当前释放不依赖旧 owner 队列 | removed | not-exported | n/a | root,serve,removed | CACHE-RETURN | n/a |

## 从调用处复核

以下片段中的 `class`、`upstream`、`owners` 和 `storage` 由调用者显式提供。假定一类、静态引用，`upstream` 所指后端支持在退出路径同步归还。本例是接口示意，不替代业务出错或展开时的清理安排。

```rust
let budget = CacheBudget::new(65_536, [65_536], 32_768, 57_344);
let config = CacheConfig {
    classes: [class],
    budget: Some(budget),
    policy: CachePolicy::default().with_credit_batch(2),
};
let cache = storage.try_init_in(upstream, owners, config)?;
let registration = cache.try_register_current_thread()?;
// 业务只在自己的访问边界使用缓存。
if registration.created {
    cache.retire_current_thread()?;
}
```

- 初始化参数为 `CacheBudget::new(block_bytes, class_bytes, low_bytes, high_bytes)`。总额非零时上限为 `usize::MAX >> 1`，并要求 `low < high <= block_bytes`；总额零时双水位都为零，禁止留存。`None` 仅去掉额外硬账。类上限不必合计为实例上限。类预留成功再争全局，计费不足与主申请失败不同。见[准入与逆序退账](../../crates/allocx-cache/src/thread_cache/budget.rs#L248)。
- 按实例内的槽号加一产生首代 tag，各代递增 N，超过 `usize::MAX >> 4` 永久耗尽。代次与阶段联合比较；`Active → Busy` 才准借本地表，析构时恢复 Active 或转隔离。显式退休和退出通知都要先取得 `Active → Closing`，同步路径进入 Draining，托管交接则发布 Ready，领取时转 Claimed。见[代次编码](../../crates/allocx-cache/src/thread_cache.rs#L424)和[关闭与交接](../../crates/allocx-cache/src/thread_cache/registry.rs#L416)。
- 托管必须同时开启 M 和 `CachePolicy::default().with_managed(true)`，由使用方另行交接并调度处理。`ReapScan` 分开报告 inspected、busy、unproven、quarantined、exhausted 和可选 work。显式解绑开始失败会隔离该槽；错误可经 TlsError 转换返回，并不一定直接叫 Quarantined。
- `removed` 的预期拒绝发生在 Cargo 解析 feature 时，未运行 Rust 编译器。
- `safety=n/a` 表示此表没有独立签收安全证明。Loom 用受限控制字模型，不证明 OS 一定通知、强制退出可恢复或上游无阻塞。Windows 与 AArch64 仅编译，未原生验证 FLS 迁移和回调；Android 未实测。

## 证据

源码定位以 `344263e` 为准。候选 `0b31a08` 的本包实现未变，以下实跑使用 Rust 1.100.1；四包联合命令按本页列出的用例归类，不把模型当成系统调用验证。交叉编译未链接或原生运行。`compile-fail / pass` 表示观察到预期拒绝，不是该配置可用。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| root | `crates/allocx-cache/Cargo.toml:12-28, crates/allocx-cache/src/lib.rs:8-83` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| plain | `crates/allocx-cache/src/lib.rs:85-252` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| plainOp | `crates/allocx-cache/src/lib.rs:256-325` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| plainMaint | `crates/allocx-cache/src/lib.rs:327-415` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| class | `crates/allocx-cache/src/thread_cache/class.rs:18-156` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| config | `crates/allocx-cache/src/thread_cache.rs:47-166` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| init | `crates/allocx-cache/src/thread_cache.rs:171-250` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| construct | `crates/allocx-cache/src/thread_cache.rs:408-422` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ops | `crates/allocx-cache/src/thread_cache.rs:261-333` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| managed | `crates/allocx-cache/src/thread_cache.rs:335-346` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| traits | `crates/allocx-cache/src/thread_cache.rs:349-406` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| policy | `crates/allocx-cache/src/thread_cache/budget.rs:15-154` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ledger | `crates/allocx-cache/src/thread_cache/budget.rs:225-349` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| regType | `crates/allocx-cache/src/thread_cache/registry.rs:88-239` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| errors | `crates/allocx-cache/src/thread_cache/registry.rs:28-86` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| reg | `crates/allocx-cache/src/thread_cache/registry.rs:345-409` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| close | `crates/allocx-cache/src/thread_cache/registry.rs:412-469` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| reap | `crates/allocx-cache/src/thread_cache/registry.rs:273-322,472-547` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| serve | `crates/allocx-cache/src/thread_cache/retention.rs:373-521` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ret | `crates/allocx-cache/src/thread_cache/retention.rs:146-155,290-362` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| drain | `crates/allocx-cache/src/thread_cache/retention.rs:20-40,196-288` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| events | `crates/allocx-cache/src/thread_cache/counters.rs:14-103` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| counters | `crates/allocx-cache/src/thread_cache/counters.rs:105-159,325-364` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| core | `crates/allocx-core/src/contracts.rs:51-345` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| blanket | `crates/allocx-core/src/capabilities.rs:13-15, crates/allocx-core/src/inspect.rs:543-554` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| plainTest | `crates/allocx-cache/tests/cache.rs:36-126` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| candidate | `crates/allocx-cache/src/thread_cache/budget.rs:372-403` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| val | `crates/allocx-cache/tests/retention.rs:135` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| late | `crates/allocx-cache/tests/retention.rs:290-353` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| speculation | `crates/allocx-cache/tests/retention.rs:402` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| pressure | `crates/allocx-cache/tests/retention.rs:449-555` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| handoff | `crates/allocx-cache/tests/retention.rs:594-664` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| layout | `crates/allocx-cache/tests/thread_cache.rs:100-211` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| cross | `crates/allocx-cache/tests/thread_cache.rs:245-416` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| model | `crates/allocx-cache/src/thread_cache.rs:559` | model | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| thread | `crates/allocx-cache/src/lib.rs:30` | compile | x86_64-unknown-linux-gnu | `cargo check -j 3 --locked --offline -p allocx-cache --features thread-local` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| thumb | `crates/allocx-cache/src/lib.rs:85` | compile | thumbv6m-none-eabi | `cargo check -j 3 --locked --offline -p allocx-cache -p allocx-sync -p allocx-lock --target thumbv6m-none-eabi` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| reject | `crates/allocx-cache/src/lib.rs:83` | compile-fail | i686-unknown-linux-gnu | `cargo check -j 3 --locked --offline -p allocx-cache --features thread-local --target i686-unknown-linux-gnu` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| arm | `crates/allocx-cache/src/lib.rs:30` | compile | aarch64-unknown-linux-gnu | `cargo check -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features --target aarch64-unknown-linux-gnu` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| win | `crates/allocx-cache/src/lib.rs:30` | compile | x86_64-pc-windows-msvc | `cargo check -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features --target x86_64-pc-windows-msvc` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| gnu | `crates/allocx-cache/src/lib.rs:30` | compile | x86_64-pc-windows-gnu | `cargo check -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features --target x86_64-pc-windows-gnu` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| removed | `crates/allocx-cache/Cargo.toml:23-28` | compile-fail | x86_64-unknown-linux-gnu | `cargo check --locked --offline -p allocx-cache --features remote-free` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

本页安全列如列出 `SAFE-CACHE`，指[组件论证与缺口](../safety/contexts.md#SAFE-CACHE)，不是单项安全签收。
