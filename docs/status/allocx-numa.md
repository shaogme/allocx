# allocx-numa：策略退化和映射所有权

[包清单](../../crates/allocx-numa/Cargo.toml) · [公开入口](../../crates/allocx-numa/src/lib.rs) · [规范](../spec/numa.md)

生产库，`no_std`，可直接依赖。默认特性为空；`inspect-ext` 同时转发给 Core 和 VM。

## 操作与配置

路径相对 `allocx_numa::`。H 指小端、64 位指针且 `target_abi = ""` 的 Linux GNU/musl（`target_vendor = "unknown"`）、Android Bionic 上的 x86_64/aarch64，或 Windows desktop GNU/MSVC 上的 x86_64（`target_vendor = "pc"`）；L 指 H 中的 Linux。裸 Linux、x32/ILP32、大端、UWP 和未验证的 ABI/运行库变体不在 H 内。H 是下层 [VM 的源码导出条件](allocx-vm.md)，不代表全部平台都已原生验证。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| N01 | `MAX_NODE_MASK_BITS; NodeSet::{try_new,words,contains}; NodeSetError` | H | 借用掩码；拒绝空切片、超长、尾零字。4096 是位数，编号范围 0..=4095，不能推断在线。 | present | exported | unspecified | SET,HOST | NUMA-POLICY | SAFE-NUMA |
| N02 | `NumaPolicy::kind; PolicyKind, Enforcement, PlacementPolicy::new / kind` | H | Default、LocalAtFault、Preferred、Bind、Interleave；构造描述不安装策略。 | present | exported | unspecified | SET,HOST | NUMA-POLICY | SAFE-NUMA |
| N03 | `NumaVmSource::try_new → NumaSetup` | H | 按值接收 VM 来源；Preferred 越界在配置前返回 InvalidNode，BestEffort 不吞掉参数错误。 | present | exported | unspecified | INIT,HOST | NUMA-POLICY,NUMA-OUTCOME | SAFE-NUMA |
| N04 | `try_new: Strict` | L 后端拒绝 | 返回持有来源的 `NumaSetup::Rejected(error)`，失败原因为 BackendRejected。该分支未先 reset，来源可能 Poisoned，仍占有原预留。 | present | exported | unspecified | FALL,STATE,REJECT | NUMA-OUTCOME | SAFE-NUMA |
| N05 | `try_new: BestEffort` | L 后端拒绝 | 重建成功才 Degraded(BackendRejected)；再准入、释放或重建失败仍 Rejected。 | present | exported | unspecified | FALL,STATE,REJECT | NUMA-OUTCOME,VM-CLOSE | SAFE-NUMA |
| N06 | `try_new: Strict` | H 非 L，不支持的策略 | 预判 UnsupportedPolicy，不用另一策略冒充。 | present | exported | unspecified | INIT,OS | NUMA-OUTCOME | SAFE-NUMA |
| N07 | `try_new: BestEffort` | H 非 L，不支持的策略 | 在原来源尝试 Default；成功才 Degraded(UnsupportedBackend)，不走重建分支。 | present | exported | unspecified | INIT,FALL,OS | NUMA-OUTCOME | SAFE-NUMA |
| N08 | `NumaInitError::{failure,into_source}; NumaInitFailure` | H | 可回收源对象，失败种类含预算与重置操作；对象不等于仍持原映射。 | present | exported | unspecified | FAIL,STATE,REJECT | NUMA-OUTCOME,VM-CLOSE | SAFE-NUMA |
| N09 | `placement_report; PlacementReport, PlacementResult, DegradationReason` | H | 只记录请求种类与结果，不携带节点掩码或驻留证明。 | present | exported | unspecified | REPORT,HOST | NUMA-OUTCOME | SAFE-NUMA |
| N10 | `page_size / reserved_bytes / confirmed_reserved_bytes / mapping_state` | H | 地址空间量与上界，未知解除时精确值不可得。 | present | exported | unspecified | VIEW,STATE | VM-CLOSE | SAFE-NUMA |
| N11 | `committed_bytes / commit_bounds / last_failure / purge_due / page_states` | H | 激活量和历史进度分开；视图不提供地址权限，维护信号不做回收。 | present | exported | unspecified | VIEW,HOST | VM-PAGES | SAFE-NUMA |
| N12 | `try_acquire_with_report → PlacementOutcome` | H | 交付一个 Extent 和策略结果；失败压缩成 SourceError。 | present | exported | unspecified | ACQ,HOST | NUMA-OUTCOME | SAFE-NUMA |
| N13 | `try_acquire_detailed` | H | 失败保留 ActivationError；退化且成功才累计。 | present | exported | unspecified | ACQ,HOST | NUMA-OUTCOME,VM-ACTIVATE | SAFE-NUMA |
| N14 | `BoundedExtentSource::max_extent_len / ExtentSource::try_acquire` | H | 转发长度上界；通用取得仅返回 Extent，不附报告。 | present | exported | unspecified | PASS,HOST | VM-ACTIVATE | SAFE-NUMA |
| N15 | `ExtentSource::release_extent` | H | unsafe；整笔归还转发给原 VM 来源，不按观测节点归还。 | present | exported | unspecified | PASS,HOST | VM-RECLAIM | SAFE-NUMA |
| N16 | `try_decommit_free / ReclaimFree` | H | 传递已确认空闲页回收的进度和错误。 | present | exported | unspecified | MAINT,PASS,HOST | VM-RECLAIM | SAFE-NUMA |
| N17 | `try_purge_step / PurgeStep` | H | 传递页数、调用、检查限额，不改变策略。 | present | exported | unspecified | MAINT,PASS | VM-RECLAIM | SAFE-NUMA |
| N18 | `try_repair` | H | 只在显式范围内修复隔离页，保留 MaintenanceError。 | present | exported | unspecified | MAINT | VM-RECLAIM | SAFE-NUMA |
| N19 | `observe_placement → PlacementObservation` | L | 当前单页节点观测；权限、地址和实际驻留可影响结果。 | present | exported | unspecified | QUERY,OS | NUMA-OBSERVATION | SAFE-NUMA |
| N20 | `observe_placement` | H 非 L | 入口存在；有效范围内也可能 Unsupported，不能报告节点零。 | present | exported | unspecified | QUERY,OS | NUMA-OBSERVATION | SAFE-NUMA |
| N21 | `try_close` | H | 转发原地关闭，有活租约拒绝，不确定解除导致封闭。 | present | exported | unspecified | CLOSE,HOST,STATE | VM-CLOSE | SAFE-NUMA |
| N22 | `try_into_metadata → VmFinish` | H | 消费包装；Retry 交回含配置及计数的来源，Lost 无地址，Closed 交回完整表。 | present | exported | unspecified | CLOSE | VM-CLOSE | SAFE-NUMA |
| N23 | `NumaVmSource: Inspect` | H | 包含内层 VM 节点。退化计成功的租约笔数，计数饱和。 | present | exported | unspecified | OBS,HOST | NUMA-OUTCOME | SAFE-NUMA |
| N24 | `diag` | H + feature = "inspect-ext" | 请求、配置、原因、退化计数与观测分开；扩展与基础退化读数不相加。 | present | exported | unspecified | OBS,DETAIL | NUMA-OBSERVATION | SAFE-NUMA |
| N25 | `PlacementSamples<N>::new / remaining / record; Inspect` | H + inspect-ext | 最多 32 个严格递增节点号；到 limit 拒收。合成或真实输入均可，批本身不存地址、不调用 OS。 | present | exported | unspecified | DETAIL,SAMPLE | NUMA-OBSERVATION | SAFE-NUMA |
| N26 | `diag / PlacementSamples` | H 且未开 inspect-ext | 不导出；直接 observe_placement 不需要该特性。 | present | not-exported | unspecified | DETAIL,QUERY | NUMA-OBSERVATION | SAFE-NUMA |
| N27 | `allocx_numa（包）` | i686-unknown-linux-gnu | 直接依赖 VM 却导入被裁掉的类型，E0432。 | partial | compile-error | unspecified | IMPORT,I686 | NUMA-POLICY | SAFE-NUMA |
| N28 | `allocx_numa（包）` | thumbv6m-none-eabi | 同一导入位置 E0432；这是实际编译失败，不是预期拒绝夹具。 | partial | compile-error | unspecified | IMPORT,THUMB | NUMA-POLICY | SAFE-NUMA |
| N29 | `自动绑核 / 隐式迁页 / 按节点释放` | H | 包装只指定放置策略，未提供上述能力。 | absent | not-exported | n/a | INIT,PASS,QUERY | NUMA-OBSERVATION | n/a |

## 如何处理一次拒绝

先读 `failure()`，再用 `into_source()` 取回对象并检查 `mapping_state()`，不能把失败当作已清理。这里描述的是[实际分支](../../crates/allocx-numa/src/lib.rs#L521-L543)，**不将 Strict 的清理顺序确立为新保证**，见 [VM-PLACEMENT](../governance/open-issues.md)。

- 从全新的来源出发，`Preferred(4096)` 在输入检查时就被拒绝，不是一次内核拒绝。`Preferred(4095)` 可表示；本机 Linux 拒绝了该节点，不能推断其他主机也如此。
- [本机回归](../../crates/allocx-numa/src/lib.rs#L915-L958)先建立一页映射，再关闭预算准入。严格请求被后端拒绝后仍保留一页预留；尽力模式确认解除旧映射后，重新申请被拒，预留为零。两者仍绑定原表，均不能继续租用。若关闭结果不确定，按 [VM 失权路径](../spec/vm.md#VM-CLOSE)处理。
- `confirmed_reserved_bytes` 的局部说明误称提交量；实现转发同名 VM 方法，表示**已确认的地址空间预留**。判断激活量要读 `committed_bytes` 或 `commit_bounds`。两者均非物理驻留数。

## 指标编码

请求码 0–4 依次为 Default、LocalAtFault、Preferred、Bind、Interleave。结果 0 为 Accepted、1 为 Degraded；退化原因 1 为后端不支持、2 为后端拒绝。默认配置不必执行非默认放置调用。选中节点的命中数加 other、unsupported、unavailable 和 other_errors 等于 attempted。重复观察计多次，不能当成唯一页数。

本次只在 Linux x86_64 跑主机用例，采样桶测试是合成输入；未核实 Windows、Android 原生行为或多物理节点分布。

## 证据

源码定位以 `344263e` 为准。本轮在文档候选基线 `0b31a08` 使用 Rust 1.100.1；本包代码与 `344263e` 相同。清单未禁止发布，不代表已发布或通过独立归档验证。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| IMPORT | crates/allocx-numa/src/lib.rs:19–23，crates/allocx-vm/src/lib.rs:72–97 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| SET | crates/allocx-numa/src/lib.rs:25–169 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| INIT | crates/allocx-numa/src/lib.rs:283–345 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| FALL | crates/allocx-numa/src/lib.rs:504–543 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| FAIL | crates/allocx-numa/src/lib.rs:213–280 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| REPORT | crates/allocx-numa/src/lib.rs:171–210,347–350 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| VIEW | crates/allocx-numa/src/lib.rs:352–391,409–412 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ACQ | crates/allocx-numa/src/lib.rs:422–444 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| PASS | crates/allocx-numa/src/lib.rs:564–602 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| MAINT | crates/allocx-numa/src/lib.rs:392–420 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| QUERY | crates/allocx-numa/src/lib.rs:446–453，crates/allocx-vm/src/reservation.rs:342–353 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| CLOSE | crates/allocx-numa/src/lib.rs:456–489 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| OBS | crates/allocx-numa/src/lib.rs:552–561,604–660 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| DETAIL | crates/allocx-numa/src/lib.rs:960–1085 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| STATE | crates/allocx-vm/src/reservation.rs:301–401，crates/allocx-vm/src/vm_source.rs:251–325 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| OS | crates/allocx-vm/src/backend.rs:63–148,289–367,371–487 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| HOST | crates/allocx-numa/src/lib.rs:683–958，默认配置、掩码与预算 | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-numa` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| REJECT | crates/allocx-numa/src/lib.rs:832–958，strict_rejection_preserves_original_v_but_best_effort_must_reacquire | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-numa --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| SAMPLE | crates/allocx-numa/src/lib.rs:1086–1166，detail_explicit_observation_counts_errors_without_fabricating_node_zero | model | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-numa --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| I686 | crates/allocx-numa/src/lib.rs:20 | compile | i686-unknown-linux-gnu | `cargo check --locked --offline --all-features --target i686-unknown-linux-gnu -p allocx-numa` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | fail |
| THUMB | crates/allocx-numa/src/lib.rs:20 | compile | thumbv6m-none-eabi | `cargo check --locked --offline --all-features --target thumbv6m-none-eabi -p allocx-numa` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | fail |

本页安全列如列出 `SAFE-NUMA`，指[组件论证与缺口](../safety/vm-numa.md#SAFE-NUMA)，不是单项安全签收。
