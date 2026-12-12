# 分片配额与原子统计：同后端基线

在当前实现、共享 Linux x86_64 环境和下述短请求轨迹上，分片有利于并发吞吐，但**不适合作为无条件默认值**。单线程更慢，所有写者挤同一片、开启全局精确峰值都明显削弱收益。持续写入时可以一次精确读都得不到。需要不限位宽的额度、严格串行准入或必得快照时，保留原有锁组合。

## 方法

- 实现基于 `5cd1719`，基准代码随本变更提交。Rust 1.100.1，`cargo bench` 优化 profile。Intel Xeon Platinum 8573C，共享机，`taskset -c 0-7` 限定 CPU 集合；未独占核心、逐线程绑核或控制 NUMA、频率。12 worker 为超额订阅。
- 同一个无状态 `System` 适配器，固定对齐 16 字节，不写 payload；每 worker 先预热 500 次，屏障后各测 6,500 对。每轮工作量固定，11 种实现顺序按 `(j + 5 × round) % 11` 轮换，7 轮；没有随机种子。速率为成功对数除以最早开始至最晚结束的时间，含每次取时成本；延迟只采成功对。延迟单位 ns、速率单位对/秒。表中各值为**各轮对应统计量的中位数**，包括末列的轮内最大延迟，不是跨轮最坏值。
- 主轨迹 64 字节，1 MiB / 1,024 块预算，低水位 16 KiB / 32，高水位 64 KiB / 128；各组均零拒绝。工作线程 `i` 使用 `i % 8` 号片。spin、mutex 是外锁保护的 `Stats<Quota<Heap>>`；combined 是 `AtomicStats<ShardedQuota<Heap, 8>, 8>` 同片绑定，默认不计峰值；combined-peak 开启精确峰值。same 与 stats-same 强制全部 worker 选择 0 号片。global 是关掉空闲缓存的分片配额，sharded 仅开配额，stats / peak 仅开原子统计。

|线程|路径|成功对/秒|p50|p99|p99.9|轮内最大值的中位数|
|---:|---|---:|---:|---:|---:|---:|
|1|spin|9039416|61|123|162|29867|
|1|mutex|8657385|77|143|160|16661|
|1|combined|5095074|144|207|224|75897|
|2|spin|3584496|433|1371|4253|187651|
|2|mutex|2334414|95|8741|30596|121802|
|2|combined|8754780|147|205|307|65887|
|4|spin|2372943|1016|7135|69903|1049897|
|4|mutex|3301277|94|18571|69547|187093|
|4|combined|15175844|198|245|339|75206|
|8|bare|43335211|42|52|119|72102|
|8|spin|1123552|2771|52260|156160|8030132|
|8|mutex|1650444|98|28568|172829|8077480|
|8|combined|13637541|201|445|599|552580|
|8|combined-peak|5228733|928|3557|28500|2135115|
|8|same|2359096|1784|6365|77955|6039630|
|8|global|6314551|658|3429|24624|369471|
|8|sharded|21966704|111|272|391|78758|
|8|stats|24362407|110|297|471|97672|
|8|stats-same|4076408|928|3912|28523|4057365|
|8|peak|5840594|733|3422|24404|3949394|
|12|spin|664336|3048|66313|4037298|40066305|
|12|mutex|1588854|94|23550|3003487|11802747|
|12|combined|11552673|206|1022|1526|1516333|

4 线程 combined 每轮 1,045–1,568 万对/秒，mutex 267–444 万；8 线程分别为 1,154–2,216 万和 98–281 万。同组速率区间未重叠。单线程 combined 中位吞吐比 mutex 低约 41%，8 线程精确峰值组比默认 combined 低约 62%。外锁组本身记录峰值；比较同语义峰值时应对照 combined-peak。受调度影响，不能用这些短轨迹宣称稳定的端到端加速比。

## 变化与压力

下表除缓存 64 B 仍为 6,500 对外，均为每 worker 3,500 对，8 线程、7 轮中位成功对/秒；括号中为中位 p99 ns。缓存对照同样用 System 上游，`ThreadCache` 只有一个 64 B、16 对齐的 class 和一个本地空槽。大请求旁路该 class，不等同于每次冷填充。调整大小使用统一 resize，无初始化范围。

|轨迹|mutex|combined|
|---|---:|---:|
|24 B|2613740 (36673)|14707566 (241)|
|4096 B|1608240 (54646)|14094262 (315)|
|64 → 256 B|1441123 (58452)|11519495 (358)|
|ThreadCache 64 B|729884 (25252)|4039369 (2677)|
|ThreadCache 4096 B 旁路|568746 (22908)|8868932 (371)|
|64 B，限 128 B / 2 块|2106345 (23960)|3239208 (2356)|

压力组 low=0、high=限额。8 线程 7 轮总拒绝率分别为 mutex 42.11%、combined 39.09%、combined-peak 59.43%、spin 60.58%。12 线程 combined、mutex、spin 的**跨轮最大成功延迟**分别为 4.03、20.05、22.30 ms。拒绝率受调度、在途预留、搬运和保守拒绝共同影响，不能用来估计保守拒绝占比；这组的成功工作量不同，不用作提速证据。可重放的保守拒绝见 [RFC 0004](../rfcs/RFC-0004-composition.md#105-shardedquota) 和 ledger 单元测试。

## 观察与成本

- 专用读者和写者同时过屏障，读者尝试 50,000 次，写者持续分配归还直到读者结束。7 轮合计可读率：1/2/4/8/12 写者为 0.461% / 0.129% / 0 / 0 / 0。改成每次尝试前 25 次 spin、每轮 10,000 次读，依次为 2.65% / 0.003% / 0 / 0.014% / 0。调度起止会影响占比；观测零成功不等于形式上证明饥饿。检查每份成功结果的 live 字节、块数和限额；停写后必能精确读到零。
- 另一轮单独打开 CPU 诊断，每 worker 35,000 对，Linux `/proc/thread-self/schedstat` 的运行时间差，仅为调度统计近似值。4/8 线程所有 worker 样本的中位 CPU 时间为 combined 8.0/8.0 ms、combined-peak 16.2/17.5 ms、mutex 27.2/53.3 ms、spin 72.3/131.9 ms。短样本可能尚未刷新，不能把零差值当作零成本。
- 本机零尺寸 inner、8 片、128 对齐的 quota / stats / combined 分别占 2,560 / 3,328 / 5,888 B。每增加一片分别增加 256 / 384 / 640 B（含写者登记）；并非堆内存或栈峰值。静态构造另有真实测试。无争用、本片命中且关闭峰值时，按实现计入两个登记字各进出一次、一次双维扣款和两个余数更新，共 7 次本地原子读改写；无全局写。不是测得的 CAS 重试次数。
- 未穷尽分片数量、分片对齐值、混合布局、冷 miss、远程归还队列、跨 NUMA 或平台；未给生产协议插入额外共享计数器，未直接测每片重试、补仓/扫描次数和栈峰值。当前为可选路径基线，不冻结 CI 性能阈值。跨 worker、暂停释放、双扫描、余额回收和错误注入属于[正确性验证](../safety/accounting-review.md)，不是吞吐实验。

## 复跑

```sh
bench() {
    taskset -c 0-7 cargo bench -p allocx --features quota-stats-lanes,blocking-mutex --bench accounting
}
cache_bench() {
    taskset -c 0-7 cargo bench -p allocx --features quota-stats-lanes,blocking-mutex,thread-cache --bench accounting
}
ALLOCX_PAIRS=6500 bench
ALLOCX_PAIRS=3500 ALLOCX_BYTES=24 bench
ALLOCX_PAIRS=3500 ALLOCX_BYTES=4096 bench
ALLOCX_PAIRS=3500 ALLOCX_RESIZE=256 bench
ALLOCX_PAIRS=3500 ALLOCX_BUDGET=128 ALLOCX_BLOCKS=2 bench
ALLOCX_PAIRS=6500 ALLOCX_CACHE=1 cache_bench
ALLOCX_PAIRS=3500 ALLOCX_CACHE=1 ALLOCX_BYTES=4096 cache_bench
ALLOCX_PROBE=1 ALLOCX_PAIRS=50000 cache_bench
ALLOCX_PROBE=1 ALLOCX_PAIRS=10000 ALLOCX_IDLE_SPINS=25 cache_bench
ALLOCX_CPU=1 ALLOCX_PAIRS=35000 bench
```
