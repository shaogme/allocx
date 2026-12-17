# Slab：同样的页和请求，分开观察索引、搜槽与归还

从仓库根目录执行。结果目录须在源码树外，且每次新建。两个变体都需要 `window`，使两种实际实现运行在同一个二进制里。只有结构轨启用 `diagnostics`；不使用 `diagnostic-events` 或 `inspect-ext`。

```sh
out="$(mktemp -d)"
for variant in native diagnostics; do
    python3 scripts/bench.py run -p allocx-slab --bench slab_ops --variant "$variant" --size smoke --out "$out/$variant"
    python3 scripts/bench.py verify --input "$out/$variant"
done
```

单核。N 是多页任务使用的页数：smoke 4，small 32，可用 `--items 2..32` 替代。单页及故障边界固定；没有 full 规格或正式性能门槛。种子决定请求字节数、跨页目标与页顺序。除 1 B 固定类外，请求最多比计时类小 6 B，对齐等于该类要求。

## native 计时；diagnostics 同轨重放

参考是 `Slab` 的 Patricia 索引，候选是 `WindowSlab` 的定址窗口。两边均用 `Inline<32>`，每边独占一个 System 预分配池，按整个池长向上取二次幂对齐，使用同一空闲位掩码算法从低地址逐页出借。每页基址按页尺寸对齐，租约都恰好一页。窗口的 32 项限制的是位置，Patricia 限制的是同时登记的页数；只在这组两者都可表示的连续地址上配对，**不是**把任意稀疏源都当成可用窗口。比较的是完整 Slab 路径，不是纯索引指令耗时。

| ID（前缀 `slab.`，后缀 `.v1`） | 页形态（64 位，单位 B） | 每条轨迹与分母 |
| --- | --- | --- |
| direct1 / direct2 | 4096，类 64/对齐 64 或 31/16；无 summary | 满页末槽释放、重取、写 1 B 标记，1 个 replacement，分别读 1 或 2 个叶字 |
| summary1 | 4096，16/16 | 同上，末槽，1 个 replacement，单层 summary |
| summary2-first / summary2 | 65536，1/1 | 同一满页形态下首槽或末槽，1 个 replacement，双层 summary |
| cross | N × 4096，23/16 | 每页随机选一个槽，按种子排列逐页释放并立即重取、写标记。始终只有一个临时空槽，分母 N 个 replacement |
| grow-trim | N × 4096，2048/64，每页恰一槽 | 从零登记页开始，取得 N 页，乱序释放后一次 trim 全部，分母 **1 个 cycle**，不是一次请求 |

页池、目录、指针表容量、顺序及初始满页在计时外准备。计时包含表内读写、地址偏移摘要与上述操作；grow-trim 包括取还整页和页内初始化，不包括 System 申请。计时外按独立的容量枚举核对几何，逐槽核对指针、标记、活块、归还字节与块数，并检查回收后的页池。32 位目标按字位宽调整 direct 的类尺寸和 summary2 的页尺寸；不能跨字宽混合样本。

结构轨不采时间。先减去预填计数，再报告**一条轨迹**的叶字读取、summary 下行读取、上下传播的更新读写、目录探测、取还页和初始化字数。释放探测含一个目录位置及 Patricia 分支，不含建删索引的开销。满页的唯一空槽须沿每层各传播两次；新页直接取得首槽，只有初始化，没有搜槽。预填字数和页几何另列，不相加。

## native 空间和拒绝

`slab.retention.v1` 对两种索引各重放 Inline、Borrowed（最小布局多借 64 B）、Allocated（独立 System 域，以 Quota 校验归还）。均绑定 32 项，4 KiB 页、35 B 类、16 B 对齐、48 B 步长，请求 9–23 B。从未取页、填满、偶数页各留一槽到 trim 空页，再释放幸存者、trim 到零、重新取得一页、再次归还，共八个截面。每种实现的分母是初次填满的客户块数加重新取得的一块，不乘六。

- 每个截面：`leased = requested + class_slack + stride_slack + vacant + page_prefix + page_tail`。前两种 slack 是活块的类取整与对齐开销；空槽可复用，不能算作内部碎片。前缀包含计数、位图和对齐。请求量由固定请求和 Inspect 活块数导出。
- `returned_total` 是累计归还给池的字节；池的 `source_backing` 不随 trim 收缩，也不是 RSS。再取再还使累计归还可大于池长。目录一次绑定，增长的是登记页数，不会在线扩大目录。trim 到零仍保留表，关闭时收回整段借入切片或释放独立表。
- `handle` 含控制字段、源句柄及内联表。只加 `external_table` 才是句柄和外部目录合计；`table_minimum`、`table_reserved`、`control_in_handle` 不重复相加。不计量测试夹具、外部配额对象、System 舍入或计时器。

`slab.refusal.v1` 不是计时样本。六次拒绝分别验证：借入表少 1 B、独立配额少 1 B、合法租约落在窗口外且整页返还、超出类、目录已满但源有页、源耗尽但目录有位。后三项在独立的单活块前态验证首尾标记、活请求字节不变和原槽可再使用。`returned` 是构造失败时收回的策略输入数，不是页数或字节。

## LiveSlot 消费端轨迹

`slab_dyn` 与原 `slab_ops` 独立，不替代其空间、拒绝和结构计数。在空闲核心（包括其 SMT 同胞）上，用仓库驱动写入新目录：

```sh
python3 scripts/bench.py run -p allocx-slab --bench slab_dyn --variant dyn \
  --cpu 14 --size small --out /absolute/fresh-output
python3 scripts/bench.py verify --input /absolute/fresh-output
```

`dyn-events` 在同一组计时案例上启用精确请求字节记账；与 `slab_ops` 的 `diagnostics` 不同，它不采结构计数。两种配置均不把失败或空间观测混入耗时。

单活槽轨在 16 KiB 页上比较固定、混合请求和显式授权。授权轨请求 17 B，在 32 B 步长的槽中取得 25 B，并读写最后一个授权字节。raw/checked 复用同一个 LiveSlot；value 传回唯一记录；默认适配轨使用仅实现按值入口的包装，经真实 `&dyn Release` 发放和归还。其余轨覆盖保持部分占用的页、满页唯一空槽、Inline/Borrowed/Allocated 及窗口的随机跨页替换、冷增长/回收和同址续签。

以上为绝对时间，不是当前实现与历史版本的配对比较。跨版本回归须冻结两端程序、核对输入与摘要并实测配对；静态轨或默认适配轨不能替代旧协议。
