# RFC 0007：共享 Map / Set 语义的显式分配哈希表

**决策**：门面默认不引入哈希集合。启用 `hash` 后默认用 Swiss 分组开放寻址；`hash-tpht` 只增加可显式选用的 Chained-FullKey，不更换既有表的后端。Chained 仍是实验功能，不能从高负载的内存数据推断操作延迟。实测、复跑命令和限制见[验收记录](../benchmarks/hash-collections.md)。

## 入口与能力

`allocx-hash` 只以 `allocx-core` 为生产依赖，不链接 Rust `alloc`、`std`，也不替调用方选择种子或读取平台随机源。调用方所选 builder 自身可以取熵。叶 crate 的默认 feature 为空；门面的 `hash-tpht`、`hash-simd`、`hash-diagnostics` 分别映射到 `tpht-chained`、`simd`、`diagnostics`。单开门面 `panic-api` 不拉入此 crate。

```rust
use allocx::{core::{Release, ReserveError}, hash::{HashMap, InsertOutcome}};
use core::hash::BuildHasher;

fn count<A: Release, S: BuildHasher>(alloc: A, builder: S) -> Result<(), ReserveError> {
    let mut map = HashMap::<&str, usize, _, _>::with_hasher_in(builder, alloc);
    map.try_reserve(4)?;
    let outcome = map.try_insert("part", 1).map_err(|e| e.error())?;
    assert!(matches!(outcome, InsertOutcome::Inserted));
    assert_eq!(map.get("part"), Some(&1));
    Ok(())
}
```

`HashMap<K,V,A,S,B=Swiss,P=Unmetered>` 和 `HashSet<K,A,S,B=Swiss,P=Unmetered>` 使用同一套所有权代码。Set 把值投影为 `()`，不为其预留机器字。别名 `ChainedMap<K,V,A,S,P=Unmetered>` 和 `ChainedSet<K,A,S,P=Unmetered>` 只接受 `u32/u64` 键。封闭的 `Backend<K>` 只选择几何；不暴露原始存储、探测令牌或第三方实现入口。表中保存真实 K，借用稳定至下一次可变操作；不从压缩片段生成临时引用。

| 能力 | Map | Set |
| --- | --- | --- |
| 构造 | `with_hasher_in`、`try_with_capacity_and_hasher_in`；后者失败返还 builder 和 A | 同左 |
| 观察 | `allocator/hasher/len/is_empty/capacity`；可选 `diagnostics/probe` | 同左 |
| 查询、删除 | `get/get_key_value/get_mut/contains_key/remove/remove_entry` | `get/contains/remove/take` |
| 批量查询 | `get_many`、`try_get_disjoint_mut`；重复命中同一槽位返回 `DuplicateHit` | `get_many` 返回原键、`contains_many` 返回成员标记；不交出可变键 |
| 写入 | `try_insert`；命中保留原键并返还输入键和旧值；失败 `into_inputs()` | 重复返还 `AlreadyPresent(K)`；失败 `into_value()` |
| Entry | `try_entry` 先验证可表示性，Occupied 丢弃多余键并能取代、借用或删除；Vacant 到 `try_insert` 才申请，失败取回 K/V | 不暴露 Map Entry |
| 容量、复制、批量 | `try_reserve/try_shrink_to_fit/clear`、`try_clone/try_clone_in`、`try_extend/try_from_iter_with_hasher_in/try_from_iter_in` | 同左 |
| 迭代 | 借用与消费、`iter/keys/values/iter_mut/values_mut`、`retain/extract_if` | 借用与消费、`iter`、`retain/extract_if` |
| 集合操作 | 无 | 惰性并、交、差、对称差、子集与不相交检查；可跨后端、分配域、builder，交集返回左侧键 |
| 标准接口 | `Debug/PartialEq/Eq`；`panic-api` 加 `insert/Extend/FromIterator/Index<&Q>/Entry::or_insert*/or_default` | `Debug/PartialEq/Eq`；`panic-api` 加 `insert/Extend/FromIterator` |

两者均实现 Core 的 `AllocatorAware/TryReserve/TryExtend`。不传预算的构造、`FromIterator` 和 `TryCloneIn/TryClone` 限定为 `P=Unmetered`；显式计费时见下文的重建预算入口。不提供默认的 builder 类型、无条件深 `Clone`、范围操作、顺序比较或依赖物理次序的容器 `Hash`。预留重排要求 `K: Hash`，无须判等；深拷贝只在克隆当前域时要求 `A: Clone`，总是用目标 builder 重新散列克隆后的键。批量失败保留已提交前缀，返还失败项，剩余迭代器从下一项继续。

仅在迭代构造中允许省略 builder 实例。`S` 由调用方选定，`B: Backend<K>` 无需 `Default`。两类表和两个后端遵守同一规则：

| 入口 | 句柄与 builder |
| --- | --- |
| `try_from_iter_with_hasher_in(input, builder, allocator)` | 原样保留两个实例，均无需 Default |
| `TryFromIterIn::try_from_iter_in` 及同名固有方法 | 传入 allocator，调用一次 `S::default()` 后委托显式构造 |
| `TryFromIterIn::try_from_iter`、`panic-api` 下的 `FromIterator` | 分别调用一次 `A::default()` 和 `S::default()` |
| `try_extend`、`panic-api` 下的 `Extend` | 在已有表上追加，既不重建也不要求默认 allocator 或 builder |

显式配置密钥、可恢复初始化或可复现实验应传入现成的 builder。`Default` 不保证安全性或可重复性。即使重建时的迁移槽号申请失败，部分表、被拒绝的键值与剩余输入仍按 RFC 0003 §4.4 恢复，不在恢复路径重新初始化 builder。

不可信输入需要应用提供秘密种子的抗碰撞 builder。同一 builder 的输出应稳定，等价键及借用视图的相等关系与哈希必须一致。违反这些逻辑条件可能导致漏查或重复，不是内存安全的先决条件。String 和 Vec 按 `str`、`[T]` 实现跨分配域内容比较和哈希，不比较或散列句柄。

## 借用键批查

`K: Borrow<Q>`、`Q: Hash + Eq + ?Sized`。输入为 `[&Q; N]`，输出按请求顺序排列。Map 和 Set 的 `get_many` 分别返回 `[Option<&V>; N]` 和 `[Option<&K>; N]`，允许重复，缺失为 `None`。Set 的 `contains_many` 返回 `[bool; N]`。每项走当前表的单键查找；N=0 不调用 builder。表不额外申请存储，栈占用 O(N)，大批请求宜分块。

`HashMap::try_get_disjoint_mut` 返回 `Result<[Option<&mut V>; N], DuplicateHit>`，只在不同请求命中同一活槽时拒绝交出引用。重复未命中不冲突。`DuplicateHit { first, second }` 是从零起算的**请求下标**，按输入顺序取最早重复的 `second` 及其首个命中位置 `first`，不泄露物理槽。例如 `[&b, &a, &a, &b]` 都命中且 a、b 不同时，报告 `(1, 2)`。

1. 在一次排他借用内先完成全部查询，保存物理槽号或缺失。即便早先的请求已重复，后续 Hash、Borrow、Eq 仍会运行；回调 panic 时表未编辑，不撤销用户自身的副作用。
2. 在形成任何 `&mut V` 前检查命中的边界、活位与两两不同，最坏 O(N²) 次槽号比较。不依赖哈希、请求等价性、TPHT 入边、Swiss 空位或载荷地址。失序的 Eq 也不能让同一活槽产生两个可变引用。
3. 不再执行回调或改表，从同一个值区基址逐槽投影。不同非零大小元素的字节区间不重叠；ZST 即使同址也按不同逻辑槽处理。返回值借用表，排除同时移除、增长或重建。

### 预计算和预留的选择

纯读同一键时保留一次 `get` 结果，读改同一键优先使用 `try_entry`。未开放跨表散列凭证：同一 builder 类型乃至 `Clone` 都不证明种子相同。若实验表内缓存散列值，仍须按当前几何重新查找并做完整键匹配，不能在重建后复用旧槽。

单机筛选（Ryzen 9 7950X、Rust 1.100.1 release、标量、ModelAllocator、2,048 个 u64 键值对）比较 N=0/1/4/8/16/32、非空批次命中率 0/50/100%、1 或 24 轮整数混合。每格 24 轮正逆序交错、同实现对照；以下为逐轮比值中位数和配对重采样的 95% 区间，非整表性能承诺：

- 24 轮混合、N=16、半数命中时，先算整批散列再探测相对顺序批查，Swiss 为 0.907 [0.904, 0.908]，Chained 为 0.809 [0.787, 0.824]。同一组 2,048 次查询分别访问 2,048 组、比较 1,106 次，及比较 4,057 次、无溢出扫描。普通 1 轮混合下相应比值 0.994 [0.990, 1.005] 和 0.988 [0.964, 1.010]。分阶段查询改变回调交错并增加暂存，先保留逐键路径。
- 同一命中键连读三次时，24 轮混合下仅缓存散列再探测，相对保留 Entry 的耗时比为 1.361 [1.361, 1.362]、1.461 [1.460, 1.462]。不据此添加公开预哈希会话。独占批查用于同时持有引用，不是标量提速：1 轮混合、N=32、全部命中时，Swiss 独占与普通批查之比为 1.638 [1.633, 1.643]。

一次性额外余量不另设策略类型：先算 `additional.checked_add(extra).ok_or(ReserveError::CapacityOverflow)?`，再将结果传给 Map 或 Set 的 `try_reserve`。这与一次请求总量的成功承诺及失败边界相同，不更改长期装载率。额外 1 项也可能改变临时索引宽度。实测 u64/u64 Map 从 28,672 项预留到 57,344 或 57,345 项，Swiss 目的槽数 65,536 → 131,072，请求峰值 1,728,512 → 2,899,968 B；Chained 从 31,700 项预留到 63,893 或 63,894 项，目的槽数 65,532 → 65,659，峰值 1,772,232 → 1,837,808 B。两者的迁移索引都从每项 2 B 变为 4 B。

## 容量与所有权协议

1. **一个主块。** 空态不申请；非空以 `Layout::array/extend/pad_to_align` 顺序排布 K、V 和元数据。每项单独按活位读写，基址与精确 request 配对归还。零大小类型不占载荷字节，但保留对齐和逻辑析构次数。全是 ZST 也要元数据。
2. **先查重。** 在旧表完成用户 Hash、Borrow 和 Eq，命中不增长。普通空位的元数据声明与写入在排他借用下连续完成，中间无用户代码、失败出口或新分配。增长先迁移旧表，随后在新几何上按缓存的哈希重新选择空位，不使用旧令牌、不再回调用户，也不增加新申请。这与把待插项预编入迁移映射等价，但只为旧项分配索引。
3. **先规划再移动。** 先检查长度、目标几何、主块和临时数组的布局。令 n 为旧活项数，M 为目标物理槽数。n=0 不申请索引；否则索引记录的是 `claim` 返回的目的槽 j，而非查询令牌、边号或链头。用 `M.checked_sub(1)` 选能无损表示最高槽的最小类型：M≤65,536 用 u16，M≤2³² 用 u32，更大用 usize；与 usize 等宽时直接用 usize。无哨兵，0 和全 1 都可用。表内同一 A 用 `BlockGuard` 依次申请新主块与独立的 `Layout::array::<I>(n)`。按不变的源活位顺序散列，仅在目标元数据占位，逐项检查窄化并写入未初始化的索引数组。Hash panic 只释放暂存块，不按规划活位析构。确认恰好 n 项后按同一活位序列逐项移动。每个目标槽只占一次，提交段只做原语扩宽与载荷搬移，无分配、索引边界断言、重哈希或用户回调。发布新块后按原请求精确释放旧壳和索引。
4. **失败不改原表。** 表示不了的请求为 `CapacityOverflow`；分配错误保留 Core 原因，不偷偷重试。Err 保留旧块、长度、容量和内容，不回滚外部回调、峰值或 Arena 游标。同步重建最多同时持有三个表用块，成功时的请求峰值为旧块 + 新块 + `n × size_of::<I>()`，不是原地 resize 的净增量。以 64 位 Swiss u64 Map 第 57,345 次插入为例，目标 131,072 槽，峰值 1,114,112 + 2,228,224 + 57,344 × 4 = 3,571,712 B；两块限制仍会失败。该公式不计分配器舍入和内部保留，详见[迁移验收](../benchmarks/hash-rehash.md)。成功 `try_reserve(k)` 后可连续插入 k 个互异新键而不向 A 再申请；这不包含用户回调自行分配。
5. **遍历和析构。** 无序迭代按活位扫描，精确长度且融合；`IterMut` 单调推进，只投影互不重叠的值，不重新借用全部载荷。消费迭代只维护物理活位，提前退出由所有者继续清理。过滤先调用谓词后删除，panic 保留当前项、已提交前缀和已改的值。普通 clear 保留块；清理先分离整表、逐项退役再析构，析构 panic 时 guard 释放原块，不重试其余用户析构（剩余对象内部资源可能泄漏），容器可重新使用但不保容量。表随 K/V/A/S、后端与预算端口各自的 Send、Sync 条件传递线程能力；不因此支持并发写入。

### 重建预算：先准入，再申请

`P: BudgetPort<Rebuild>` 由表持有，从构造到归还主块期间不可替换。默认 `Unmetered` 为零大小类型，不增加主块字段、申请或生产依赖。启用预算时，调用方既可传入独立端口，也可借用同一端口汇总多张表的费用。多个端口共用一本账时，各自只退自己取得的部分。计量口径遵守 [RFC 0004](RFC-0004-composition.md)；它们不是可相加的物理用量，也不是 RSS。

| Map / Set 入口 | 所有权和失败行为 |
| --- | --- |
| `with_budget_in(builder, allocator, port)` | 空表不申请、不收费。调用方在构造表前完成端口登记 |
| `try_with_capacity_and_budget_in(n, builder, allocator, port)` | 失败的 `BuildError` 返还 builder 和 `(allocator, port)`；n=0 同空表 |
| `try_from_iter_with_budget_in(input, builder, allocator, port)` | 失败的 `CollectError` 返还带原绑定的前缀、失败项及迭代尾部 |
| `try_clone_with_budget_in(allocator, destination_port)` | 目标单独准入；不复制源票。回调展开时由目标回收自己的前缀和新块 |
| `try_reserve_detailed(k)`、`try_shrink_to_fit_detailed()` | 同普通预留、缩容。表自身的准入拒绝为 `RebuildError::Budget`，超限时带边界、轴、追加量和可用量；布局和下游错误为 `RebuildError::Reserve`。用 `reserve_error()` 映射到一般错误，不读共享 last-error |

普通 `try_reserve`、`try_shrink_to_fit`、插入、Entry、迭代扩展和 `panic-api` 原入口共用以下协议。预算不足保留 `ReserveError::Alloc(AllocError::quota_exceeded())`，不伪装成布局溢出；失败的插入仍可取回输入。例：在明确的请求边界同时约束三项：

```rust
use allocx_core::{Endpoint, Rebuild, Release, ReserveError};
use allocx_hash::{HashMap, Swiss};
use allocx_quota::{Book, BudgetLimits, Overlap};
use core::hash::BuildHasher;

fn grow<A: Release, S: BuildHasher>(alloc: A, builder: S) -> Result<(), ReserveError> {
    let book = Book::<2>::new(BudgetLimits::unlimited()
        .with_overlap(3_571_712, 3)
        .with_transient(2_457_600)
        .with_metadata(425_984));
    let alloc = Overlap::new(alloc, book.bind::<Endpoint>().expect("endpoint slot"));
    let port = book.bind::<Rebuild>().expect("rebuild slot");
    let mut table = HashMap::<u64, u64, _, _, Swiss, _>::with_budget_in(builder, alloc, port);
    table.try_reserve(57_344)?;
    for key in 0..57_345 {
        table.try_insert(key, key).map_err(|e| e.error())?;
    }
    drop(table);
    book.stop_admission();
    assert!(book.is_drained());
    Ok(())
}
```

- **O** 是 `Overlap` 所见的全部尚未归还的独立请求及块数。表本身不重复收费。在没有其他请求时，记旧、新主块的精确请求为 B、N，独立迁移索引请求为 I；旧表为空但持有主块时 B 仍非零，旧表没有活项时 I 为零。
- **S** 是受控重建的额外预占。B 非零时收 N + I，B 为零时收 0。首次插入和直接预分配一致。清墓碑、缩小和替换一张 `clear` 后的空表也可能需要 S。匹配旧键、查 Entry 及容量足够的写入不取新票；已预留的容量不因随后关闭准入而失效。
- **M** 是实际控制区和迁移索引，不含 K/V、主块尾部对齐填充或分配器的私有结构。旧控制区保留到旧壳交还。先由 `Plan` 和 `IndexPlan` 求出准确字节数，再将 S 和「新控制区 + I」合为一次预占；拒绝时不申请任何新块。I 同时落在 O、S、M 中但只申请一次。用户回调自身的申请不属于可预测的 S/M，仅在走相同受控端点时计入 O。
- **顺序**：先建立预算守卫，再建立新主块和临时索引守卫。任一申请失败或 Hash 展开，先退临时块，再取消整笔 S/M 预占。搬移开始后不再准入。发布后按精确请求交还旧壳，再退旧控制区 M，交还索引，最后将新控制区从预占转为持有并结清临时费用。新控制区始终被覆盖；事务中峰值看 `peak_charged`，不要把 `peak_held` 当成迁移上界。清空没有归还主块时保留 M；空表缩容、析构展开、消费迭代器提前结束均由分离块的守卫在归还后退 M。忘记拥有者不触发退款。

下列为 `u64/u64` Map 在受控端点的可复算边界。Chained 两行从 31,700 项分别预留到表列的**总项数**，并非在第一次预留后再追加一项。

| 后端与目标项数 | 新物理槽 | I（B） | O 峰值（B / 块） | S 预占（B） | M 含旧控制区（B） |
| --- | ---: | ---: | ---: | ---: | ---: |
| Swiss 57,345 | 131,072 | 229,376 | 3,571,712 / 3 | 2,457,600 | 425,984 |
| Chained 63,893 | 65,532 | 63,400 | 1,772,232 / 3 | 1,204,072 | 201,491 |
| Chained 63,894 | 65,659 | 126,800 | 1,837,808 / 3 | 1,269,648 | 265,034 |

Swiss 例中，S 或 M 少 1 B 都在申请新主块前被拒，O 仍为 1,114,112 B。若仅 O 少 1 B 或只许 2 块，S/M 已准入；索引申请被拒，O 的尝试量为 3,571,712 B，成功峰值为 3,342,336 B，回滚后剩旧表。可用 `cargo test -p allocx-hash --all-features --test rebuild_budget --test rehash --test ownership` 核验费用与所有权；大表跨宽度实验不在 Miri 下执行。两块迁移 H2 仍是历史实验，生产仍走上述 H1 协议。

### Swiss 重建计时与复现

在 Linux x86_64、Ryzen 9 7950X、Rust 1.100.1 release（单 codegen unit）、CPU 4 的独占计时窗口，比较三种版本：`2d4afba`、本版 `Unmetered`、本版借用本地账本的 S/M 端口。使用无 SIMD 的 `u64/u64` Map、同一固定混合函数和 `ModelAllocator`，不打开 O。每轮先预留并填满 3,584 项，再自动增长到 3,585 项。单步只量最后一次插入；整轨包含空表构造、预留、全部插入、检查及销毁，不含账本初始化和端口登记。每轮三笔成功申请，旧块 69,632 B、新块 139,264 B、索引 7,168 B，峰值 216,064 B；计费版的 S、M 上限和实测收费峰值分别为 146,432、19,456 B。没有拒绝样本。

每组先做 12 对 A/A，再做 60 对 AB/BA 交替。各进程预热 32 轮，按校准结果每批 1,524 次，最短单步累计 62.34 ms；另采 512 次单操作延迟。下表使用逐对 B/A 耗时比的中位数，方括号为以进程对为单位、10,000 次配对重采样的 95% 区间。A/A 批次区间均落在 0.95–1.05，p99 均落在 0.90–1.10。

| B / A | 时间窗口 | 每批均耗时之比 | 单操作 p50 之比 | 单操作 p99 之比 |
| --- | --- | --- | --- | --- |
| Unmetered / 基线 | 单步 | 0.9930 [0.9787, 0.9972] | 1.0008 [0.9983, 1.0060] | 1.0016 [0.9977, 1.0072] |
| Unmetered / 基线 | 整轨 | 0.9936 [0.9872, 1.0012] | 1.0083 [1.0032, 1.0146] | 1.0083 [1.0023, 1.0150] |
| S/M / Unmetered | 单步 | 1.0094 [1.0025, 1.0208] | 0.9987 [0.9881, 1.0071] | 1.0013 [0.9940, 1.0088] |
| S/M / Unmetered | 整轨 | 1.0141 [1.0071, 1.0253] | 1.0027 [0.9995, 1.0109] | 1.0093 [1.0005, 1.0146] |

本例中启用 S/M 的单步批次均耗时由 42.61 增至 42.93 µs，整轨由 82.35 增至 83.43 µs（各侧中位数）。结论只适用于此几何与成功路径，不能外推至小表、Chained、共享账本或下游拒绝。

[复现脚本](../../scripts/hash-rehash/budget.py) 用相同的 [Rust 负载](../../scripts/hash-rehash/budget.rs) 离线编译三组二进制。请确保本地有基线提交，将 `BENCH_LOCK` 设为所有重载任务约定的同一个锁文件，并选择允许使用的 CPU。编译获共享锁，预热、校准和计时获排他锁；若批次不足 50 ms 则整对加倍重测。A/A 越界时换新目录用 `--target-ms 162` 加长，仍越界则不据此做性能判定。

```sh
out="$(mktemp -d)/hash-budget"
python3 scripts/hash-rehash/budget.py --base 2d4afba --cpu 4 \
    --lock "$BENCH_LOCK" --output "$out"
python3 scripts/hash-rehash/budget.py --summary "$out/samples.csv"
```

## 同轨性能测量

使用 [HashMap / HashSet 基准协议与实测](../plans/hash-crate.md) 中的 `scripts/bench-hash.py`。
分别构建标量 Swiss、显式 SSE2 和实验性 Chained；每种独立对照标准库，不以全特性构建代替默认后端。
同一驱动先预检轨迹和结果，再独立测量吞吐、单步延迟、分配请求、结构、预算拒绝与上游失败。
受控 builder 只是实验输入，不是面向不可信数据的默认建议。小规模、对照不稳和标准库无等价协议的结果不得解释为发布达标。
既有 replay、rehash 与预算对照仍各自适用原先的轨迹，不把它们的带诊断时间混入纯计时表。

## Swiss

控制区每个物理槽 1 B。固定 16 槽一组，组数 G 为二次幂；低位选起始组，高 7 位为指纹。`FF` 是 EMPTY、`80` 是 DELETED。按前 G 个三角数模 G 依次探测，逐步相加而不直接乘大整数。若两项重复，则 `(j-i)(i+j+1)` 应被 2G 整除；恰好一个因子为偶且小于 2G，不可能。每组先检查完所有指纹候选，再用任一 EMPTY 停止，途中缓存首个可重用的 DELETED。

已有 EMPTY 的组删除时直接留空；否则记为 DELETED，不截断后续组的查找。令 M=16G、t 为墓碑数，维持 `len+t ≤ 7M/8`，报告容量为 `7M/8−t`。删除可能降低容量，但不会减少承诺的剩余插入次数。耗尽新增预算又不能复用墓碑时，目标不超过 3M/4 则同尺寸重建，否则扩大。显式预留直接选能覆盖目标的几何。最坏查找可扫全表，极端碰撞的重排可为二次工作量。标量为参考；仅显式开启 simd 的 x86_64 SSE2 构建采用整组比较，Miri 和其他目标保持标量。

## TPHT Chained-FullKey（实验）

控制区由每槽链接、每头链接、槽活位和头标记组成，共 `M + H + ceil(M/8) + ceil(H/8)` 字节（本节 M 指物理槽数）。共享池每桶 127 槽。默认正请求 R 选 `M = 127 × ceil((R+ceil(R/39))/127)`，容量 `C=M−ceil(M/40)`。H 是至少容纳 `ceil(C/4)` 个头的最小二次幂，哈希低位选头。自动增长优先增加一半容量，偏好几何越界才退至最低请求。`diagnostics` 可配 `ChainedConfig<DENSE,SHORT>`：DENSE 为假用 95%（分母 19/20），SHORT 为真取 H≥C。

- 单字节入边 ID 分为 `Next(i)=i` 和 `Head(q)=M+q` 两个不相交的域；两次定盐混合派生候选桶，可重复。编码为 `127×choice+lane`，254 表示链尾，255 表示溢出槽。混合只决定布局，不是安全哈希。解码验证类别、范围和活位；查找或截尾至多沿 M 条链接。普通槽恰有一条可达入边，绝不以哈希替代全键比对。
- 选空位较多的候选桶；两桶都满就从同一池全局取空槽，保留完整键、标记 SPILL 并置头的 `may_spill`。溢出项不在普通链上。因为 `len<C≤M`，该操作无须外部 stash。查找或查重未命中普通链时，若仍有溢出且此头置位，要扫描池中溢出活槽。删除不清头标记，允许假阳性；clear 或重建重算。最坏为全池扫描，不承诺常数时间。
- 入边不同就不能剪贴原码。删除中间槽时只将同一链尾的 K/V 移进孔位，保留该位置原链接，截断真正的尾入边并清尾活位，包含相邻尾的情形。过滤沿各头逐链推进，每次删除后在原入边继续检查未访问的替补项，最后再遍历纯溢出槽；物理递增扫描加在线尾补位会漏项。
- 不实现按值解码的压缩键。原键借用、溢出全键、额外头与位图均计入成本。该实现没有去摊销增长；是否值得高密度使用，需分别验证 Map 和 Set 的请求字节、峰值和长轮换尾延迟。

## 附录：集合与显式查询样本（`inspect-ext`）

Map 与 Set 各自输出一个根，不要求 allocator 可观察或键实现额外 trait。表自身的 `MemoryStats` 留空；`backend` 的 0/1 分别是 Swiss/Chained，即使未分配也由类型决定。Swiss 墓碑比用同一时刻的 deleted/slots，空表无分母；Chained 为 NotApplicable。Chained 头数、活 spill 与自重建或清空后的 spill 放置累计不是同一量；`marked_heads` 与 `longest_chain` 预扣 heads + slots 后共扫一次元数据。

`LookupSamples<B, SET>::new(every)` 拒绝零；`get_observed` 只走一次原查询，正常返回后每第 every 次记样，Hash/Eq 展开不推进。Map 与 Set 及不同后端不能混桶。独立样本根按命中/未命中、比较次数、Swiss 组数或 Chained spill 扫描槽数分别分桶：0、1、2、3–4、5–8、9–16、17–32、33–64、65+。采样批次可以跨同类表，既非表的终身统计也非全部普通查询；周期相关和末桶歧义不能推断精确尾延迟。

`diagnostic-events` 下重建计量存在 Raw 之外，仅统计已有主块的重建。`rehash_plan_peak_bytes` 在准入前按旧主块 + 新主块 + 实际迁移索引 request 记计划上限；`rehash_held_peak_bytes` 在旧块、新主块 guard、索引 guard 各阶段按实持求峰值，用户 Hash 展开后仍保留峰值。`rehash_completed` 仅在所有权移动、旧壳与索引归还、预算确认后增加。首次容量申请、隐含后端取整、用户回调分配和 RSS 不在口径内。
