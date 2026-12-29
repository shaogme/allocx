# 半开区间预订日历

默认读取内置[四条编辑](fixtures/edits.txt)。也可指定一个不超过 8192 字节的 UTF-8 文件。时间是 0 到 1440 的分钟，区间始终为 `[起点, 终点)`。分配域是 32 KiB 调用方存储上的 Bump Arena；单块逻辑释放不表示游标或物理占用同步归还。

```sh
cargo run --locked --manifest-path examples/Cargo.toml -p allocx-example-booking-calendar
cargo run --locked --manifest-path examples/Cargo.toml -p allocx-example-booking-calendar -- examples/booking-calendar/fixtures/reject.txt
```

输入为 `assign START END A`（单个大写 ASCII 状态）或 `erase START END`。默认编辑把 0..60 订为 A，再合并相邻 B 并擦除 25..35。结果是 `0..20 A, 20..25 B, 35..50 B, 50..60 A`，查询窗口内的空档只有 25..35，第 60 分钟空闲。可与[稳定输出](fixtures/expected.txt)逐行核对。

第二条命令**预期失败**。末条编辑 35..35 不合法，标准错误显示拒绝原因和未消费的请求，先前已提交的映射仍打印到标准输出。这里是逐项提交，不是整个脚本的事务。测试在每一步与逐分钟模型比较，并用真正耗尽的 Arena 和按实测申请序号注入的拒绝检验改写窗口的失败原子性。
