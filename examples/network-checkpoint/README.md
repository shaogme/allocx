# 服务依赖图的检查点

服务 10→20 有类别 1、2 两条链路，20→10（3）成环，20→30（4）能继续传播，服务 40 孤立。节点载荷是业务服务号；边载荷是链路类别。快照里的端点序号仅在该份快照内有效。旧图的节点句柄既不是业务 ID，也不能用于验证新图是否为同一个服务。

```sh
M=examples/Cargo.toml
cargo run --locked --manifest-path "$M" -p allocx-example-network-checkpoint
cargo run --quiet --locked --manifest-path "$M" -p allocx-example-network-checkpoint -- --export
cargo run --quiet --locked --manifest-path "$M" -p allocx-example-network-checkpoint -- --restore examples/network-checkpoint/fixtures/alternate.json
cargo run --quiet --locked --manifest-path "$M" -p allocx-example-network-checkpoint -- --normalize examples/network-checkpoint/fixtures/reordered.json
```

无参数命令先导出再恢复，显示发布前后的 BFS：从 10 可达 [10, 20, 30]。alternate 的方向和拓扑不同，发布后可达 [10, 40]。`--normalize FILE` 仅在通过同一恢复路径后重新导出候选，不要求输出的节点顺序或 JSON 字节序列固定。

在线图、一次性候选、遍历/快照临时数据分别使用各 32 KiB 的 Arena；不把候选和旧图放在同一长期 Bump 区。输入上限是 4096 字节、16 节点、32 边。恢复还要验证 JSON 已读完、端点在界内、服务号唯一且存在入口 10；任一步失败都不替换旧图。`--restore` 对非法文档返回非零并输出仍在线的影响面。源码仅演示一次交接；多轮服务应在没有遗留借用且所属 owner 都退役后再复用失效候选的存储，不能反复消耗同一 Bump 域。JSON、主机 I/O 开销不在这些域的额度内。
