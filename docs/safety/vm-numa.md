# VM 与 NUMA：回执先于结算

[系统边界](../status/allocx-sys.md)处理 OS 错误码与字节区间。VM 持有唯一的解除映射权，确定/不确定页分开结算。

<a id="SAFE-VM"></a>
## 先证明这片地址仍归当前来源

[VmBackend](../../crates/allocx-vm/src/backend.rs)是内部不安全边界。来源独占管理整段虚拟映射及调用方借出的元数据，表外存储也不能在活期内被替换、重映射或私改权限。预检页长、布局、地址端点和实际基址相位；[构造和计费](../../crates/allocx-vm/src/reservation.rs#L238-L267)按完整映射和完整借表分别准入，不能按用到的表前缀少算。构造中断仍应保留未清责任。保留地址不等于可写，索引只给候选，原始指针由仍活的 base 派生。

核查 [平台声明](../../crates/allocx-sys/src/vm/native.rs)及[原生实现](../../crates/allocx-sys/src/vm/native.rs)：Linux/Android 的页长、映射、保护、丢弃、解映射与 Windows 的系统信息、预留、提交、去提交和释放分别依赖正确 ABI、页边界、字节单位及返回值。`MAP_FAILED` 与零地址不是一回事；不能因为地址不适于构造 `NonNull` 就忘掉成功映射的清理责任。Linux 的[放置调用](../../crates/allocx-sys/src/numa/linux.rs)另查系统调用号、掩码最高位和数组活期。模型返回的是脚本回执，不能证明 OS 确实按这些方式失败。

### 一次失败可能留下三个区间

在有效映射的稳定点，按[页状态](../spec/vm.md#VM-PAGES)逐页对账：R、C、L、Q 互斥，合计为映射页数。租约另按笔计数。R 是保留空闲，C 是确认激活的空闲，L 已出租，Q 待确认。激活字节下界为 `(C+L)×页长`，上界再加 Q，均不是 RSS。

| 状态变化与位置 | 最后可能失败处、提交和清理 |
| --- | --- |
| [查找与激活](../../crates/allocx-vm/src/vm_source.rs#L539-L742) | 只对可用映射中的 R/C 全区间工作。为新增 R 的激活预占费用；批次回执划分已确认前缀、未知中段、未改变后缀。前缀可保留为 C，未知转 Q，不能给无效回执部分授信。未完成全段不交半笔租约；全段可写且排他后才发布 L。 |
| [退租](../../crates/allocx-vm/src/vm_source.rs#L758-L795) | [完整租约](engines.md#SAFE-SOURCE)是调用前提。相邻 L 可能来自不同租约，范围扫描不能证明未拆拼。结束所有派生访问后，`release_extent` 只作 L → C，不调 OS，不退激活费用。 |
| [维护与修复](../../crates/allocx-vm/src/vm_source/maintenance.rs#L30-L100) | 丢弃只从 C 开始，确认 C → R 才能冲销；不确定转 Q 并隔离费用。显式修复确认 Q → C 才能复用，已隔离部分不能再收费。不在 L 中找洞，空闲链也需要可写页。 |

同批回执落表前不能重入或公开半更新的索引。分开记录[引擎退根](engines.md#SAFE-BUDDY)、[整段租约结算](engines.md#SAFE-SOURCE)、实际丢页和[账本变动](accounting.md#SAFE-QUOTA)。失败不意味着“系统什么也没做”。

[关闭](../../crates/allocx-vm/src/reservation.rs#L355-L407)先证租约笔数为零，包括 Drop 和策略重建。确认整段解除才撤销对应预留、激活及隔离责任，未解绑的借表另计。失败且证实仍持有才可重试；无法确认时清掉 base，保守隔离，**绝不再以旧地址查询或解除**。失权后的历史页表不能作为已激活量下界，旧 Q 也不能再隔离一次。

复核 [页状态模型](../../crates/allocx-vm/src/model.rs) 与 [恢复用例](../../crates/allocx-vm/src/recovery.rs)。不要对真实活租约打洞，或通过二次解映射构造负例。按[目标状态](../status/allocx-vm.md)识别真正可用的后端；仅能导入诊断常量不是平台执行证据。

<a id="SAFE-NUMA"></a>
## NUMA：拒绝时仍可能持有不可交付的映射

[配置入口](../../crates/allocx-numa/src/lib.rs#L301-L343)要求策略参数可表示、掩码范围有效，不能由此推断节点在线。后端不支持、参数错误和已尝试安装但失败是不同分支。[VM 配置](../../crates/allocx-vm/src/reservation.rs#L301-L341)在已尝试安装失败后可以把来源置为 `Poisoned`，不能据此继续出租。

- [Strict 拒绝路径](../../crates/allocx-numa/src/lib.rs#L521-L543)带来源返回，未保证事先解除映射或退还预留。`Poisoned` 不等于失权。调用方须检查返回的来源，而不是再次按保存的地址清理。
- 同一分支的 BestEffort 先尝试重建。旧映射确认解除后才可再次准入和预留；若新预留失败，不得回到旧 base。只有重建、重设索引和相位后才能宣告退化成功。
- [转发](../../crates/allocx-numa/src/lib.rs#L564-L602)保持原租约和 VM 维护边界。退化成功按租约计；节点查询是时点观测，不证明将来驻留，也不授权触碰未交付区间。

[NUMA 状态与用例](../status/allocx-numa.md)分开记录导入、后端可用性和运行结果。不能用交叉编译、某台主机上的拒绝或模型结果保证其他内核、权限和拓扑下的恢复。
