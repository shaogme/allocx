# VM：查段、页状态转换和隔离恢复

从仓库根目录执行。以下三种构建各自生成一份[公共协议](../../../../docs/benchmarks/README.md)结果；目录必须是源码树之外的新路径。普通计时不启用诊断，恢复测试不计时。

```sh
out=$(mktemp -d)
for variant in native diagnostics; do
    python3 scripts/bench.py run -p allocx-vm --bench vm_reclaim --variant "$variant" --size smoke --out "$out/$variant"
    python3 scripts/bench.py verify --input "$out/$variant"
done
# 可选：Linux 运行者至少能锁住一页自己的匿名内存。
python3 scripts/bench.py run -p allocx-vm --bench vm_recovery --variant mlock --size smoke --out "$out/locked"
python3 scripts/bench.py verify --input "$out/locked"
```

均为单核、单线程、`--part all`。N 指基础页数，P 指运行时查询的基础页字节数。smoke 用 128 页，small 用 1,024 页，`--items 64..8192` 可指定 N（例如 `--items 257`）。不定义 full 或性能门槛。低八位种子决定触页字节，查段按种子改变碎片布局。所有比较在当前构建内完成；不与另一次程序运行的样本配对。

## vm_reclaim

**热查段。** 在 N 个逻辑页前后共预留 15 个保护页，按真实映射基址分配前、后缀，使两侧逻辑原点均对齐 16 页。预激活全区，每组最多 7 个已提交空闲页后留 1 个活页，最后留连续 `32 + seed % 7` 页。独立计算首个合法相对偏移，逐页检查夹具和还原后的状态。对齐填充位置可能随映射地址改变，物理索引的叶边界也可能不同。

| 案例 | 每个 probe 的含义 | 对照 |
| --- | --- | --- |
| `vm.{bitmap,runs}.fit.v1` | 申请 8 页、页对齐，命中后归还 | Flat |
| `vm.{bitmap,runs}.aligned.v1` | 申请 8 页、16 页对齐，命中后归还 | Flat |
| `vm.{bitmap,runs}.reject.v1` | 请求比连续尾段多 1 页，必须因碎片返回 Exhausted | Flat |
| `vm.columns.aligned.v1` | 带 8/16 页对齐列的 Runs 查找 16 页对齐段并归还 | 无额外列的 Runs |

计时包括成功路径的逻辑归还，不是内部 find 的净时间；不含夹具建立和最终关闭。diagnostics 对同样的探测记录单步差量：搜索、候选、页/字检查、树访问、退化、写回；另测当前对齐下最大可租段。核对无额外激活，以及未配置对齐列的 Runs 是否回退。不同单位不能直接相除。

**八个独立转换。** native 在 Bitmap 上用单调时钟累计每个转换的独立时间段，包含读钟开销，不包含建表、其他转换、核验或 CSV。除 commit 和 decommit 将每批最多 16 页与最多 1 页同轨配对外，其余只报绝对值（批上限 16）。ID 均为 `vm.<操作>.v1`。

- reserve 为预备好元数据后的预留和绑定；close 为关闭空预留并复位表。
- commit 为全新预留申请 N 页，不触页；first-touch 对新租约每页写一个字节。
- release 在已激活区域重复整段借还，只计归还，不触发 decommit。
- decommit 在写过 N 页再归还后，申请丢弃 `N*P-1` 字节并核对向上取整。
- reactivate 在未写入的映射被丢弃后重新申请；retouch 则先将旧租约写脏，归还、丢弃并重租后再次逐页写入。两条触页案例按页计，读回在计时外；其他六条按一次转换计。

**保留轨迹。** `vm.retention.v1`（native/space）和 `vm.activity.v1`（diagnostics/structure）都跑 Flat、Bitmap、Runs 各两种批长上限 1、16。N−1 页前段和一个活尾页一起激活并写入，只归还前段。明确丢弃前 ⌊N/2⌋ 页并验证剩余状态；再次租用混合区间、写入、归还，每次允许一次后端调用做有界 purge，直到只剩活尾页；核对其内容，归还、丢弃并关闭。每一段的累计后端调用及批宽与纯计时分开。

`metadata` 是 VM 计划要求的借用表字节数，不含宿主对齐余量。`reserved` 是地址空间，`active` 是 VM 确认的激活量，`discard-accepted-total` 是累计获后端确认的丢弃字节，因重租可超过映射长度。这些都不是物理回收量。**未采样 RSS**：对应指标为 unsupported、值留空；不以零或丢弃字节代替。

## vm_recovery / mlock

`vm.isolation.v1` 在 Runs 上保留末页活租约，锁住前段的第 3 页；归还前段后每批丢弃两页。Linux 对锁页所在批的 MADV_DONTNEED 应拒绝：首 2 页已确认，接下来 2 页进入隔离，其余页状态不变。failure 的 step 为失败批的零基起点，completed 为已确认页数，live_before/after 为用户仍持有的尾页字节数。在未修复和只修复一页时均拒绝跨隔离区租用；分两步完成修复后，使用新租约解锁、写入并重试丢弃。验证活尾页内容和最终关闭。

structure 记录确认前缀、激活上下界、隔离数、修复和重试。隔离期间精确激活量未知，单列为 unsupported。锁页权限不足、实际后端行为不符合预期或未恢复均使运行失败，不冒充拒绝案例成功，也不影响另外两个构建。
