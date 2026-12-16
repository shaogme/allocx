# allocx-observe：验证一次读数是否跨过写入

`no_std` 生产叶包，可直接依赖，禁止 unsafe，无常规依赖和 Cargo 特性；Loom 仅开发依赖。清单未禁止发布，未验证发布归档。整包按 `target_has_atomic = "ptr"`（以下记作 P）门控。根路径是 `allocx_observe`，门面没有同名模块；[分片配额](allocx-quota.md)与[原子统计](allocx-stats.md)在各自可用时重导 `SnapshotError`，平台范围比 P 小。

观察者只验证已遵守协议的原子数据，**不是保护载荷的锁**。它不把并发写入非原子数据变为安全操作。

## 接口与配置

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| O01 | `Padded::new / get` | P | 当前按 128 B 对齐封装，get 只借用；不据此断言硬件缓存行宽。 | present | exported | unspecified | API | OBSERVE-WRITE | SAFE-OBSERVE |
| O02 | `Observer<N>::new / default / write` | P | 固定 N 个写入通道，索引越界 panic。所有被测写入均须受 guard 覆盖，相关原子按 SeqCst 访问。 | present | exported | unspecified | Writer,Models | OBSERVE-WRITE | SAFE-OBSERVE |
| O03 | `Writer::drop` | P | 结束写区间，不恢复被破坏的标记；计数停用后不回绕。遗忘 guard 不是正常退出。 | present | exported | unspecified | Writer,Release,Models | OBSERVE-WRITE | SAFE-OBSERVE |
| O04 | `Observer::try_read / SnapshotError` | P | 单试读门，采样回调至多一次；自行报告 Busy 或 Disabled。全部标记存活才返回值。Corrupt 供上层账本表示不可信状态。 | present | exported | unspecified | API,Reader,Release,Models | OBSERVE-VALIDATE,OBSERVE-UNAVAILABLE | SAFE-OBSERVE |
| O05 | `Observer::reset` | P；独占 | 排除所有写者后重置探针，不重置外部数据。 | present | exported | unspecified | Reader,Models | OBSERVE-UNAVAILABLE | SAFE-OBSERVE |
| O06 | `Observer / Padded / Writer / SnapshotError` | 非 P | 可构建空库，不导出上述符号。目标检查仅证明库编译，不是消费者导入测验。 | present | not-exported | unspecified | API,Thumb | OBSERVE-VALIDATE | SAFE-OBSERVE |

## 可复核证据

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| API | `crates/allocx-observe/src/lib.rs:1-51`、`crates/allocx-observe/src/lib.rs:59-67`、`crates/allocx-observe/Cargo.toml:1-12` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Writer | `crates/allocx-observe/src/lib.rs:70-105` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Reader | `crates/allocx-observe/src/lib.rs:107-148` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Release | `crates/allocx-observe/src/lib.rs:150-188` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Models | `crates/allocx-observe/src/lib.rs:190-270` | model | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-observe --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Thumb | `crates/allocx-observe/src/lib.rs:8` | compile | thumbv6m-none-eabi | `cargo check --locked --offline --target thumbv6m-none-eabi --no-default-features -p allocx-classes -p allocx-route -p allocx-shard -p allocx-quota -p allocx-observe -p allocx-stats` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

该包运行 4 个 Loom 模型，含跨片混合对、写者重叠、读者互斥及停用清理。模型范围不等于所有交错；不保证持续有写入时共享读取最终成功。实际包装器的宿主交接用例见[分片配额的证据](allocx-quota.md#可复核证据)。

本页安全列如列出 `SAFE-OBSERVE`，指[组件论证与缺口](../safety/accounting.md#SAFE-OBSERVE)，不是单项安全签收。
