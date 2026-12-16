# Buddy 基准的计量边界

从仓库根目录执行。输出目录必须不存在；两个变体各自运行、各自复核。

```sh
python3 scripts/bench.py run -p allocx-buddy --bench buddy_ops --variant native --size smoke --out /tmp/buddy-native
python3 scripts/bench.py verify --input /tmp/buddy-native
python3 scripts/bench.py run -p allocx-buddy --bench buddy_ops --variant diagnostics --size smoke --out /tmp/buddy-diag
python3 scripts/bench.py verify --input /tmp/buddy-diag
```

两者使用相同的 4 个 4 KiB 根、16 B 最小块、9 个阶。整个池按 16 KiB 对齐，使不同侧的 Patricia 路径形状一致。源为 4 个独立的 BufferSource，不使用 OS 页回收。smoke 的 N = 8，small 的 N = 256，允许 `--items 1..256`。N 仅改变 scatter 及空间、结构轨的小块个数；其余为固定形状。无 full 规格或达标阈值。

## native：不带诊断计数

借用精确尺寸的缓冲区（Borrowed）和向独立 System 域申请表（Allocated）各自与 Inline 配对，均为 Native 链接。每个 cycle 的工作量如下，不将一轮时间标成一次请求的延迟。

| 计时项 | 每轮包含 | 计时边界 |
| --- | --- | --- |
| bind | 建立源、绑定元数据、取得首根、销毁并归还 | 几何和调用方 backing 已准备；Allocated 的申请与释放在内 |
| hit | 申请并归还一个叶块，原阶命中 | 左兄弟预先固定，最后核对标记并释放 |
| split | 申请并归还一个叶块，跳过 8 个空阶，从整根分裂再完全合并 | 从已持有的空根开始 |
| scatter | 依次申请 N 个叶块，按种子打乱的顺序归还 | 一根已就绪，排列预生成；每批次初始化一次栈上槽表 |
| trim | 从零租约开始，申请 4 个根级块、全部释放并 trim | 初始根在计时前已归还；本轮应退回 16 KiB |

空间轨先占 3 个根级块，最后一个根申请 N 个叶块。释放至仅剩一个有标记的叶块时，trim 只能归还 3 根。验证标记并释放该叶块，第二次 trim 才能归还最后一根。六个截面独立记录：

- requested 为请求量；occupied_classes 含取整；leased 为租约字节；returned_total 为累计归还。source_backing 始终是调用方的 16 KiB，既不是 RSS，也不是 trim 后仍由 Buddy 持有的量。
- handle 包含源描述符、控制字段和可能的内联表。external_table 是外置表的精确切片或请求。两者合计仅说明句柄和表的逻辑大小。control_in_handle、table_reserved、bitmap_in_table 是分项，不能再次相加；不含夹具未借出的空间、System 舍入或计量代码。
- 失败轨单独验证借用表少 1 B、外置表配额少 1 B、Index16 全局叶号溢出，再验证 4 个活块上超大请求和根数耗尽不破坏原内容。前三个是相互独立的第 0 步；returned 为收回的策略输入数，不是字节数。

## diagnostics：只测结构，不混入吞吐

用相同的空间轨重放内联表上的 Native、Index16、Index32，记录链接宽度、表布局、合并检查数和显式查找经过的 Patricia 分支数。分支计数不含建删根的索引维护。末块归还必须执行 8 次同阶成员检查。两种窄链接编码的是全域叶号，最大值保留；本实验只覆盖四根共 1,024 叶的共同能力域，不把结构数据解释成速度对比，也不外推到超出表示范围的配置。
