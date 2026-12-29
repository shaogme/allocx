# allocx 应用示例

这里的三个命令行程序是独立的 Cargo 工作区，不随 allocx 发布。它们演示三个问题：谁能用容量余量、一次编辑拒绝后还拥有什么，以及怎样跨重建识别同一个业务对象。由 [allocx 规范](../docs/spec/core.md) 定义分配契约；示例不是新规范，也不是微基准。

从仓库根目录运行（Rust 1.100.1 或更新）：

```sh
cargo run --locked --manifest-path examples/Cargo.toml -p allocx-example-bounded-ingest
cargo run --locked --manifest-path examples/Cargo.toml -p allocx-example-booking-calendar
cargo run --locked --manifest-path examples/Cargo.toml -p allocx-example-network-checkpoint
```

| 应用 | 核心组合 | 现场可核对的现象 |
|---|---|---|
| [受限批处理](bounded-ingest/README.md) | Buffer、Buddy、Quota、Vec | 相同 171 行分别提交为 128+43 与 170+1；拒绝的那一行进入下一批 |
| [区间编辑](booking-calendar/README.md) | Buffer、Arena、RangeMap | 单项失败返还输入，早先成功的半开区间仍可查询 |
| [图快照恢复](network-checkpoint/README.md) | Buffer、Arena、Graph、Serde | 只有完整候选才替换在线图；按业务号比较方向、平行边和影响面 |

在仓库根运行 `python3 scripts/check-examples.py` 可复跑独立工作区的格式、Clippy、测试、三个 CLI 和逐包依赖隔离检查；需安装 `cargo-cop`（CI 固定 0.3.32）。示例不将宿主 I/O、JSON、文本解析或测试框架的内存计入业务分配域，也不以进程 RSS 代替请求及授权量。子工作区锁文件随示例提交，生产工作区不依赖示例。
