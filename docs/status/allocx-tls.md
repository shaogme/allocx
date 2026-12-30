# allocx-tls：持有值和绑定静态对象是两条路径

生产包，`no_std`，可以直接依赖，依赖 `allocx-core`，在支持的目标经 `allocx-sys/tls` 调用线程或 fiber 的本地键；无 Cargo feature 表。归档已用隔离的临时 registry 与新 consumer 验证，不表示已经发布。下列名字均相对 `allocx_tls::`。门面经 `tls` 导出 `allocx::tls`；只开门面的 `thread-cache` 不会打开这个别名。

**L** 表示 Linux GNU/musl 的 pthread、Android Bionic 的 pthread 或桌面 Windows PC GNU/MSVC 的 FLS，并具备 8 和 32 位原子。此为[源码门控](../../crates/allocx-tls/src/lib.rs)，不是所有目标都运行过的承诺，也不同于[线程缓存的更窄条件](allocx-cache.md)。`LocalKey<T,A>` 要求 `T: Send + 'static`、`A: Allocate + Release + Sync + 'static`；`T` 可以不实现 Sync。`StaticBindingKey<T>` 的操作要求 `T: StaticBinding`。参见[上下文契约](../spec/tls-cache.md)。

## 操作与配置

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| T01 | `LocalKey::new` | L | const，持有静态分配器引用；描述符可转移和共享，尚未创建原生键 | present | exported | unspecified | key | TLS-CONTEXT,TLS-OWNED | SAFE-TLS |
| T02 | `LocalKey::try_with` | L | 可创建键并等待创建完成，不分配状态；无值 NotInitialized；独占闭包的借用不能逃出 | present | exported | unspecified | key,owned,local | TLS-OWNED | SAFE-TLS |
| T03 | `LocalKey::try_with_if_initialized` | L | 不建键、不等初始化；尚未开始、创建中或无值为 NotInitialized，中毒单列 | present | exported | unspecified | key,owned | TLS-OWNED | SAFE-TLS |
| T04 | `LocalKey::try_with_or_init` | L | 无值时申请整个 TlsState，完整初始化才发布。有值跳过初始化；拒绝递归；失败清理受原生槽撤销结果限制 | present | exported | unspecified | owned,cleanup,local | TLS-OWNED,C4,C5 | SAFE-TLS |
| T05 | `LocalKey` 状态的原生退出清理 | L，pthread | 回调非用户入口；清槽、标记、防重入，独占后先 drop 值再归还原状态块；不能确认时中毒并可保留 | present | not-exported | n/a | cleanup,abi,local,arm,i686 | TLS-EXIT,C6 | SAFE-TLS |
| T06 | `LocalKey` 状态的原生退出清理 | L，Windows | FLS 析构只消费系统传入的记录；仅当已确认当前槽就是这份记录时创建清理哨兵，绝不改写删除者的另一份绑定 | present | not-exported | n/a | fls-wine,cleanup,abi,windows,mingw | TLS-EXIT | SAFE-TLS |
| T07 | `TlsError`、Display、Error | L | 非穷尽，区分 KeyCreation、Backend、Allocation、NotInitialized、Reentrant、Poisoned、ZeroSizedBinding | present | exported | unspecified | error,local,static | TLS-OWNED,TLS-BINDING | SAFE-TLS |
| T08 | `StaticBinding::on_exit` | L | Sync + Sized + 'static；通知不等于独占，不展开、不重入、不做无界工作。共享状态自行同步 | present | exported | unspecified | binding,callbacks,static | TLS-EXIT | SAFE-TLS |
| T09 | `StaticBinding::binding_key` | L，pthread | 可提供进程期稳定键供防重入；保护安装失败跳过通知。默认 None 须自己排除重登 | present | exported | unspecified | binding,callbacks,inject | TLS-EXIT | SAFE-TLS |
| T10 | `StaticBinding::binding_key` | L，Windows | 方法存在，FLS 静态回调不据此查询调用者的槽，只用实参 | present | exported | unspecified | binding,callbacks,windows | TLS-EXIT | SAFE-TLS |
| T11 | `StaticBindingKey::{new,default}` | L | 空描述符，无分配状态，T 不变型；Send + Sync | present | exported | unspecified | binding | TLS-CONTEXT,TLS-BINDING | SAFE-TLS |
| T12 | `StaticBindingKey::current` | L | 不创建、不等待；标记报 Reentrant；None 不是已脱绑证明 | present | exported | unspecified | bind,abi,inject | TLS-BINDING | SAFE-TLS |
| T13 | `StaticBindingKey::bind` | L | 仅在空槽安装非零大小静态对象；建键失败可重试，Backend 可能已写入，不可据此复用 | present | exported | unspecified | bind,inject,static | TLS-BINDING | SAFE-TLS |
| T14 | `StaticBindingKey::begin_detach` | L | 对象须匹配；成功换成 DETACHING，失败保留对象，其他使用需另行排除 | present | exported | unspecified | bind,inject | TLS-BINDING | SAFE-TLS |
| T15 | `StaticBindingKey::end_detach` | L | 只清显式标记，不移除另一对象或退出标记；失败不恢复旧绑定 | present | exported | unspecified | bind,static | TLS-BINDING | SAFE-TLS |
| T16 | 删除键、枚举或强制回收其他上下文 | L | 没有这些 API。通知缺失不是接管许可 | absent | not-exported | n/a | key,bind | TLS-CONTEXT | n/a |
| T17 | `allocx_tls` | 非 L | 整个包拒绝编译，不是静默空根 | present | compile-error | n/a | target,reject | TLS-CONTEXT | SAFE-TLS |

## 平台差异与证据边界

Linux 和 Android 走 pthread；原生键分别用无符号和有符号 32 位值，Android 在边界保留位模式。Windows 走 FLS：静态绑定空读时重查 LastError，复查仍为空且错误为 0 或 87 时只作未观察到。不能把这套规则套给 `LocalKey` 的普通读取。见[平台实现](../../crates/allocx-sys/src/tls.rs)。

`safety=n/a` 表示不在此表签收回调证明。同一键在父、子 fiber 均有值时，Wine 11 重现了旧版本删除子 fiber 后丢失父绑定；表中 fls-wine 在修复后验证父值保留、两者析构次数正确。原生 Windows 仍未验证。本次另在 x86_64 Linux GNU/musl 原生系统与 AArch64 GNU 的 QEMU 模拟器上执行了 TLS 测试；Android 未实测。拒绝项还伴有平台符号或原子操作缺失诊断，不把显式 compile_error 当成唯一诊断。

## 证据

历史证据的源码定位以 `344263e` 为准；`0b31a08` 行为变更前的原始用例，四包联合命令按本页列出的用例归类。新增 fls-wine 使用新候选；实际链接与仿真不等于原生 Windows 验证。`compile-fail / pass` 表示观察到预期拒绝，不是该配置可用。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| target | `crates/allocx-tls/src/lib.rs:29-36` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| key | `crates/allocx-tls/src/lib.rs:80-211` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| error | `crates/allocx-tls/src/lib.rs:44-78` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| owned | `crates/allocx-tls/src/lib.rs:221-370` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| cleanup | `crates/allocx-tls/src/lib.rs:399-541` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| binding | `crates/allocx-tls/src/binding.rs:40-96` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| bind | `crates/allocx-tls/src/binding.rs:99-201` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| callbacks | `crates/allocx-tls/src/binding.rs:254-291` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| fls-wine | crates/allocx-tls/tests/local_key.rs | emulated | x86_64-pc-windows-gnu，Wine 11（非原生） | cargo test -p allocx-tls --target x86_64-pc-windows-gnu | b8942f1ce931be482b865c66181eed0be399e971b8710829e69a698497c87801 | pass |
| abi | `crates/allocx-tls/src/platform.rs:5-158` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| local | `crates/allocx-tls/tests/local_key.rs:179-251` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| static | `crates/allocx-tls/tests/static_binding.rs:21-104` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| inject | `crates/allocx-tls/src/binding.rs:297-383` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| reject | `crates/allocx-tls/src/lib.rs:34` | compile-fail | thumbv6m-none-eabi | `cargo check -j 3 --locked --offline -p allocx-tls --target thumbv6m-none-eabi` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| i686 | `crates/allocx-tls/src/lib.rs:29` | compile | i686-unknown-linux-gnu | `cargo check -j 3 --locked --offline -p allocx-tls --target i686-unknown-linux-gnu` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| arm | `crates/allocx-tls/src/platform.rs:50` | compile | aarch64-unknown-linux-gnu | `cargo check -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features --target aarch64-unknown-linux-gnu` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| windows | `crates/allocx-tls/src/platform.rs:63` | compile | x86_64-pc-windows-msvc | `cargo check -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features --target x86_64-pc-windows-msvc` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| mingw | `crates/allocx-tls/src/platform.rs:63` | compile | x86_64-pc-windows-gnu | `cargo check -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features --target x86_64-pc-windows-gnu` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

本页安全列如列出 `SAFE-TLS`，指[组件论证与缺口](../safety/contexts.md#SAFE-TLS)，不是单项安全签收。
