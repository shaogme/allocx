# 单线程 Rc（rc-v1）

在仓库根目录运行。每个结果目录必须是源码树外的新路径；两次运行互不构成配对。

```sh
out="$(mktemp -d)"
for variant in fallible panic-api; do
    python3 scripts/bench.py run -p allocx-rc --bench rc_ops --variant "$variant" \
        --part all --size smoke --out "$out/$variant"
    python3 scripts/bench.py verify --input "$out/$variant"
done
```

仅限 hosted 单 worker。smoke 每轨迹 64 个独立控制块，small 为 4096；
可指定 `--items 1..=65536`，暂无 full 规模规则。每个种子生成同一组有序 u64；
操作、分母和计时边界如下。所有计时只比较成功路径（过期升级的预期结果为 None），
两侧使用相同的 Word 载荷、System 后端和预分配的夹具。检查、计数采集与故障注入不计时。

| case（均以 rc. 开头） | 计时内每单位所做的事 |
| --- | --- |
| new / drop-last | 向预留槽构造一个新所有者，或销毁一个预建的末个强所有者（无弱引用），分开测量 |
| clone-drop / downgrade-drop / weak-clone-drop | 强克隆、降弱或活弱克隆一次，立即丢弃所得句柄；每个回合不是两次独立样本 |
| upgrade-live / upgrade-expired | 一次升级尝试、累计成功数并丢弃结果。过期组在计时前已销毁末个强所有者 |
| make-unique / make-shared / make-weak | 一次写时复制入口和一次加一；每轮重建独占、另有强引用、仅另有弱引用三种前态。验证原址、旧值保留或旧弱引用失效 |

默认 fallible 用 try 接口；panic-api 仅测上述五种句柄回合，用 Clone、downgrade、
upgrade，预建夹具仍用 try_new_in。两者均在计时前验证强弱计数和升级所得对象身份；
不通过篡改私有计数器制造溢出。只有计时轨与 std::rc::Rc 配对。

fallible 另测两个无计时、无 std 对照的轨道：

- space：layout.u64 / layout.aligned64 / layout.zst。逐块持有一强一弱、只留弱、全释放，
  记录申请与归还的累计次数、实测单块 request 大小/对齐和当前存活请求字节。
  控制块含借用的跟踪分配器句柄，并非计时轨零大小 HostSystem 的布局；不含外部夹具、
  跟踪缓冲、分配器额外开销或 RSS。即使载荷为零大小，也须分配控制块。
- failure：reject-new / reject-shared。最后一次构造或共享分离被拒绝，记录零基步骤、
  成功前缀及其摘要、返还项数和拒绝前后存活字节。前者返还原值和原分配器，后者保持
  原强引用共享且没有按值转入项。都必须能原位重试，并在结束后归还所有成功申请。
