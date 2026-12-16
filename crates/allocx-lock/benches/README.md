# 原始阻塞锁基准

从仓库根目录用 [统一入口](../../../docs/benchmarks/README.md) 运行。下面的 CPU
编号是示例，按实际可用的物理核调整。每个目录必须是新路径，且在仓库之外。
`--timeout-s` 限制单个进程的运行时间。

```sh
out=$(mktemp -d)
python3 scripts/bench.py run -p allocx-lock --bench raw_mutex --variant native --part solo \
    --size smoke --out "$out/solo"
python3 scripts/bench.py run -p allocx-lock --bench raw_mutex --variant native --part shared \
    --size smoke --threads 4 --cpus 0-3 --out "$out/shared"
python3 scripts/bench.py run -p allocx-lock --bench raw_mutex --variant instrumented --part queue \
    --size smoke --threads 4 --cpus 0-3 --out "$out/queue"
for part in solo shared queue; do
    python3 scripts/bench.py verify --input "$out/$part"
done
```

每项分别测 `raw` (RawMutex) 和 `fifo` (FifoRawMutex)。两者交接语义不同，不报告
等价实现的成对比值。worker i 在开始前固定到 cpus[i] 并回读单 CPU 掩码；
不把协调线程当成负载。所有序号从 0 开始。smoke 只检查能否执行、核对与封存，
不支持 full。没有可移植的锁调度保证，混跑结果不能说明速度或公平性达标。

## native：不启用插桩或诊断

| part | 每种锁的场景 | worker 数 | 分母 |
|---|---|---:|---|
| solo | solo、try-free | 1 | 无竞争 lock 或成功 try_lock 次数 |
| shared | shared-0、shared-32、shared-256 | 2–64 | 共享一把锁的所有 lock 次数，后缀是临界区内额外的 spin_loop 次数 |
| shared | try-held | 2–64 | worker 0 持锁，其余每个 worker 只做必然失败的 try_lock，持有者不计入分母 |

每个活跃 worker 每轮执行 N 次，smoke=64、small=2048，可用
`--items 1..1000000` 覆盖。每次成功后在锁内为共享字加上 worker 序号加一；
使用 Relaxed load/store 而非原子加法，安全核对最终内容，不替被测锁实现互斥。
检查每次尝试的结果、总调用数、以 seed 为初值的闭式累加结果以及 join 后能再次获锁。
这不是互斥正确性的形式证明。多 worker 同时起跑不保证每次都会排队。

- timing：每批连续执行完整轮数，不在轮间重启 worker。计首个 worker 开始至最后一个
  结束的墙钟时长，包括临界区、释放和调度偏斜，不相加线程时间，不计启动、绑核、
  起跑前的屏障、join、终态检查。无逐次读钟。换算吞吐用总操作数除以该时长。
- tail：每条原始样本重新运行一轮，只为 seed 选定的一个 worker 的一次
  lock/try_lock 调用读钟，到返回为止，不含后续临界区与 unlock。该位置写入 plan。
  样本数由种子和采样数决定，非整轮吞吐的倒数，不代表所有调用者的最坏等待。
- metrics：独立重跑，按 worker 记录绑核、调用数、CLOCK_THREAD_CPUTIME_ID 差值
  (不可用则记 unsupported) 和 256 对相邻读钟的总耗时，含循环成本，不从 tail 扣除。
  单独指定 `--lanes tail` 不会生成读钟开销，需一起选 `tail,metrics`。

## instrumented：只检查晚到与通知，不做吞吐或 tail

queue 要求 3–64 个 worker；smoke=2 轮、small=32 轮，`--items 1..1024` 指回合数。
worker 0 持锁；其余按 plan 中的种子轮转顺序逐一入队。看到前一位已实际入队
才启动下一位，最后一位为晚到者。队列至少触发一次后端 wait 后才允许释放。
wait_calls 和 wake_calls 是调用次数，不保证每次都真正睡眠或唤醒。

两种锁共享进程级后端计数器，每轮开始前重置、全员 join 后读取。持锁期间不可能出队，
避免把自由竞争下入账和出账的先后差当成实际队深。每轮核对峰值、末值为零、wait/wake、
授予序号的完整排列以及最终可再次获锁。FIFO 另要求授予顺序等于已确认入队顺序；
LIFO 的通知顺序不等于一般情形下的授予承诺。按轮记录计数，按
`轮号 × 等待人数 + 入队序号` 记录 worker、授予次序和自原持有者发起释放至该次获取的
纳秒数（包括前序交接和调度，不是纯系统调用延迟）。

准备与确认排队使用 10 秒截止时间。出错由持有线程正常释放，其他线程等待原始调用
结束，不摘链、不取消或强制终止单个 waiter。若原语本身卡住，由统一驱动超时终止
整个子进程组，运行不能封存。
