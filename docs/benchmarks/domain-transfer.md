# LinkedList 同域转接：边界操作与本机复测

实现决策与迁移见 [RFC 0008](../rfcs/RFC-0008-allocation-domain.md)。测量关注两个不同问题：整表追加是否访问表内节点，以及在非端点插入时定位的代价。这里测的是转接，不包含创建节点、释放节点或克隆 T。

## 结构计数

在 `cargo test -p allocx-deque --lib` 中，单元测试 `whole_list_work_is_constant_and_only_interior_gap_traversal_scales` 统计转接专用的链接读写；计数器只在 `cfg(test)` 存在。每个源表含 n 个节点。除接收表为空一列，目标也预置 n 个节点。表中为单次调用读取 / 写入的**节点链接字段数**，不含表头、表尾和长度等容器字段。记录器在建表后及转接、复位后比较完整事件序列并检查没有溢出。

| n | 整表追加至空表 | 整表追加至非空表 | 在目标 ⌊n/2⌋ 插入整表 | 新增申请 / 释放 / resize |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 0 / 2 | 0 / 3 | 0 / 3 | 0 / 0 / 0 |
| 64 | 0 / 2 | 0 / 3 | 32 / 4 | 0 / 0 / 0 |
| 4096 | 0 / 2 | 0 / 3 | 2048 / 4 | 0 / 0 / 0 |

n=1 的中点是首插。整表追加只需首尾信息，工作量不随源长度增加。真正的内部间隙需要从较近端走至边界；不能据此宣称任意 splice 是常数时间。x86_64 的 `Node<usize>` 仍为 24 字节、对齐 8，与两个链接和一个字长的布局一致；静态 `DomainRef` 为一个引用。节点和原有普通 allocator 上均没有域字段。

## 时间

2026-12-13，Linux x86_64 共享虚拟环境，系统报告 Intel Xeon Platinum 8573C。Rust 1.100.1、Cargo release、无自定义 target-cpu。固定逻辑 CPU 6；11 轮取中位数，不用不同 CPU 的历史结果作对照。复跑：

```sh
cargo build --locked --release -p allocx-deque --example domain_transfer
taskset -c 6 "${CARGO_TARGET_DIR:-target}/release/examples/domain_transfer"
```

预建 Arena、追踪器和表后预热 64 次往返。追加在一空一满的两表间往返，每轮 100,000 次往返，除以两倍往返数得到单次耗时。中点实验从两个长度均为 n 的表开始，计一次整表插入和一次区间抽回，**报告完整往返**；三档每轮分别为 50,000、15,625、256 次往返。测量包括循环、`black_box` 及成功路径检查，排除预分配、校验、日志复制和清理。两段各自验证分配器事件增量为零。

| n | 整表追加 ns / 次 | 中点插入 + 区间抽回 ns / 往返 |
| ---: | ---: | ---: |
| 1 | 8.70 | 15.47 |
| 64 | 6.19 | 77.59 |
| 4096 | 7.09 | 11498.68 |

小量级计时受调度和代码布局影响，不做跨平台延迟承诺。常数工作量以链接计数和提交代码为据，时间仅作本机观察。

## 可复验的安全边界

- `cargo test --locked -p allocx-deque --all-features`：两表长度 0..=6 的 2,352 组间隙与区间，逐节点对照地址、值、长度、前后链接和端点；固定种子 8,192 轮双向编辑，对照序列并注入一次分配失败，检查混合方向迭代。拒绝路径覆盖边界优先级、不同根和合法空区间；仅向无节点指针的预检层传入合成长度或不匹配请求。另测含借用、无 Clone、高对齐、ZST 析构、源先销毁和 clear unwind。
- `cargo test --locked -p allocx-testkit --test domain`：同根引用和动态对象、同上游不同根、ZST、栈槽复用；用逻辑记录比较端点、所有者、指针和精确请求。错误记录不传给 unsafe 后端。单元数据槽验证完整 resize 覆写；默认 helper 验证故障保留、同址前缀增长与移动后的多段映射。
- `cargo test --locked -p allocx --all-features --test domain`：配额用尽后仍能转接；不同账本、不同 lane、不同路由拒绝；验证净增长 resize、Fallback header、两种专用阻塞锁与 SpinLock 的跨线程释放、缓存归还和正常退出的 TLS 远程释放。此项原生运行于 Linux x86_64，不替代其他 OS 的运行验证。
- `sh scripts/check-domain-contract.sh` 先编译外部正例，再逐项检查 25 个负例；已接入 `sh scripts/check-compile-fail.sh`。另跑 `sh scripts/check-dependencies.sh` 和 `sh scripts/check-no-alloc-link.sh`，后者实例化动态成员与两种专用阻塞锁，检查链接产物中有转接代码而无 Rust 全局分配符号。
- Miri 使用 `MIRIFLAGS=-Zmiri-strict-provenance` 和 nightly 解释器，分别运行 testkit 的 `--test domain`、deque 的 `--lib` 和 `--test transfer`、门面的 `--all-features --test domain`，以及 sync 的 `--all-features --test mutex` 中两种分配器锁的能力转发测试。解释器缩小了穷举、随机和计数规模；TLS 的原生退出回调不在 Miri 项内。定向通过不代表全平台或全仓库 Miri 覆盖。
