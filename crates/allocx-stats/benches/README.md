# allocx-stats 基准

在仓库根目录运行。结果和锁放在仓库外；选择当前进程有权使用的不同物理核。以下示例中的 0–3 可换为其他核。

```sh
results="$(mktemp -d)"
python3 scripts/bench.py run -p allocx-stats --variant local --size smoke --out "$results/local"
python3 scripts/bench.py run -p allocx-stats --variant concurrent --threads 4 --cpus 0-3 --size smoke --out "$results/concurrent"
python3 scripts/bench.py run -p allocx-stats --variant inspect --size smoke --out "$results/inspect"
for v in local concurrent inspect; do python3 scripts/bench.py verify --input "$results/$v"; done
```

三套入口都使用支持指针原子的原生 Linux；`smoke` 为 128 次，`small` 为 8,192 次，另可指定 `--items 1..65536`，不支持 `full`。单个分配回合指从 System 申请 64 B、对齐 16 B，写入并读回由种子和 worker 确定的一个字节，按原请求释放。每侧单独建夹具。吞吐不含额外上游计数、逐步读钟或结束检查；上游计数在 verify 和 metrics 中独立重放。

- **local / stats_ops**：`atomic`。裸 System、Cell、Atomic Off 各报绝对值；Atomic Exact 与 Cell 只在单线程并且都精确记峰值时配对。尾延迟每条只测一个回合，`stats.clock` 另报 256 次相邻读钟间隔的中位数，不扣除。只跑 `--lanes tail` 时不会生成读钟指标，需要时选择 `tail,metrics`。
- **concurrent / stats_workers**：`atomic`。固定 64 个内联记录，1–64 个绑核 worker。每人运行相同数量的回合；分母是所有 worker 的总回合数，耗时从最先开始至最后结束，不累加各核时长。逐 worker 分片对共享 0 号片分别测 Off 和 Exact（单 worker 退化成同路对照）；另测 Off 下由相邻片归还与本片归还，单 worker 使用 0→1。这是同域跨片，不跨线程转交指针。独立预检持有一波活块，逐个归还并检查聚合余额；真实并发后核对静止快照、上游配平和峰值边界。
- **inspect / stats_inspect**：`atomic,inspect-ext`。先注入 1–4 次含两类错误的拒绝并保留一个活块，再单独计时清空缓冲、创建输出和捕获。比较问题不同，均报绝对值。节点、计数、扩展缓冲独立截断。快路径与显式全选都只读取 AtomicStats 实际支持的廉价 snapshot 状态，不虚构深扫。饱和项仅用外加的 `AtomicEvent` 子节点验证 `MAX` 与溢出标志的传递，Stats 本体饱和另由包内单元测试验证。
