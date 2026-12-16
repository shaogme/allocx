# Arc：把句柄操作与控制块生命周期分开

按仓库 [基准协议](../../../docs/benchmarks/README.md) 运行。要求 Linux 和
`target_has_atomic = "ptr"`；无指针宽度原子的目标不提供 Arc，不能用锁模拟后计入结果。
`loom` 是现有 dev-dependency，仅在库的单元测试中替换原子实现。基准链接普通
`allocx-arc` 库，不运行 Loom 模型。所有计时对照都是同一轨迹、相同持有关系下
成功的 `std::sync::Arc` 操作；两端使用 System。没有可恢复错误语义的 std
对照不会进入拒绝轨。

在仓库根目录执行，示例中 0、1 必须换成允许使用的不同物理核：

```sh
out="$(mktemp -d)"
for v in fallible panic-api; do
  python3 scripts/bench.py run -p allocx-arc --bench arc_ops --variant "$v" \
    --part single --size smoke --cpu 0 --out "$out/$v-single"
  python3 scripts/bench.py run -p allocx-arc --bench arc_ops --variant "$v" \
    --part workers --size smoke --threads 2 --cpus 0,1 --out "$out/$v-workers"
done
python3 scripts/bench.py run -p allocx-arc --bench arc_audit --variant fallible \
  --part all --size smoke --cpu 0 --out "$out/audit"
for dir in "$out"/*; do python3 scripts/bench.py verify --input "$dir"; done
```

## 计时

`arc_ops` 的 `fallible` 不开特性，使用 `try_*`；`panic-api` 独立构建，仅比较
存在该入口的强弱引用操作，不将准备时的 `try_new_in` 算作 panic 版创建。
构造失败或引用计数异常会中止测量，不能当作较快样本。所有 case 名及 lane
见本包 Cargo.toml。下面的 N 为每条轨迹的 `items`，不支持 full；各目标均可
显式选择 `--items 1..=65536`。

- `single`（smoke 128，small 4096）绑定一核。`arc.strong-clone`、
  `arc.downgrade`、`arc.weak-clone`、`arc.upgrade.live` 保留一对原始强弱
  引用，重复获取并释放非末个句柄。每个单位是一次获取加对应释放，不是
  两次独立采样。`arc.upgrade.expired` 在最后一个强引用消失后计 N 次尝试；
  两种升级均消费返回状态。计时外核对引用数、值、升级与失效。
- 仅 `fallible`：`arc.new` 从准备好的 8 字节值创建 N 个独立 owner 并写入
  已预留数组，不计最终析构。`arc.drop-last` 仅释放预建的唯一强引用，
  `arc.drop-last-weak` 仅释放已经失效的最后一个弱引用；每个单位释放一个
  控制块。`arc.mut.unique/shared/weak` 各做 N 次可变访问并翻转最低位，
  分别验证原地更新、保留同伴的旧值、断开原弱引用。每轮重建夹具、校验和
  清理不计时。
- `workers`（smoke 2048，small 65536）要求 2–256 个 worker，数量等于 CPU
  列表长度。第 i 个 worker 绑定并核对 `cpus[i]`，所有线程就绪后再开始。
  `arc.shared.{strong,upgrade}` 在同一控制块上分别执行强克隆或升级活弱
  引用；`arc.private.*` 为每个线程使用单独控制块。两种布局均使用对齐
  128 字节的载荷，减少不同块共享缓存行。每个 worker 有一对长寿命强弱引用，
  每次获取后读取 u64 累加，再释放。每条轨迹的分母为 **N × worker 数**，
  一批的分母另外乘迭代数；时间取最早开始到最晚结束的墙钟跨度，不求和，
  不包含建线程、绑核、起跑屏障或 join。保留调度错位和抢占；不是单次延迟。

## 空间与拒绝

`arc_audit` 仅用 `fallible`，一核，smoke 32、small 4096。使用试验载荷
`Ticket`（值与析构/复制状态引用），控制块保存显式的跟踪器引用，不是
计时用的零大小分配器。空间只统计控制块的真实请求字节、峰值、块数、
累计归还和载荷析构，不含跟踪器、夹具、RSS 或系统分配器保留。
`arc.lifetime` 验证 N 块从创建、同伴和弱引用接管、仅剩弱引用到完全归还；
最后强引用负责析构，但不得提前释放弱引用持有的控制块。

拒绝轨只记录首次拒绝，重试与最终归还单独验证。`arc.reject-new` 保留
N−1 项，拒绝最后一次申请，核对并重试原值和分配器。`arc.reject-separation`
与 `arc.reject-payload` 先创建 N 项，保留最后一项的同伴，再在第 N+1 步
分别拒绝新块或拒绝载荷复制。两者都必须保持原所有权与活字节不变，后者还要
核对未发布的新块已归还。只在新建失败时把显式交回的输入记作 returned。
不伪造生产计数溢出；小上限注入由库单元测试负责。
