# 合约的修改、查证与切换

[现行条款](../spec/README.md)回答「应当怎样」；[组件状态](../status/README.md)
回答「这个版本在这个配置下有什么」；[安全论证](../safety/README.md)解释前提、
提交点和未证明的边界。三者不能互相代替。遇到冲突，保留可重现的反例并交给维护者
[裁决](open-issues.md)，不要靠文件日期或相邻段落决定哪个说法有效。

## 谁可以改变约束

1. 提案人在 [registry.toml](registry.toml) 登记未使用的 `AX-1001` 起编号，
   将问题、反例、选择、否决项和代价写入 `decisions/AX-编号-主题.md`。
   ID 永久保留。`proposed` 只是提案；可登记拟议补丁，不能修改现行条款。
2. 实现者和受影响的使用方分别复核兼容性、错误恢复、迁移与依赖方。
   涉及安全边界时核对对应的 `SAFE-*`、调用方义务和平台反例。
   没有实现或平台实测时明确写缺口，不能据此弱化保证。
3. 经维护者明确采用，记录 `accepted`、唯一递增的正整数 `sequence`、
   可追溯的审核依据 `approval`、兼容性 `compatibility`、迁移 `migration`
   和安全复核 `safety_review`。一次提交同步决议、全量现行页、受影响的状态与论证。
   未采用则为 `rejected` 或 `withdrawn`，写明 `reason`。非采用态没有序号。
4. 已关闭的记录及其决议文件冻结。新信息用新编号处理。被取代是按作用域推导的结果，
   不抹掉原来的采用事实。同一决议的部分作用域可仍然有效。

脚本能核对字段、版本链和链接，不能代替批准或判定签名、协议是否真的相容。
同一次变更里有歧义、缺少在用安全义务的去向，或无法在发布包内验证编译输入时，不切换。

## 从登记表读出唯一版本

`version = 1`。`[pages]` 把每个**生效**作用域映射到相对 `docs/` 的
`spec/主题.md`。作用域用小写 ASCII 字母、数字、点或连字符，如 `core.release`；
不是文件名、模糊描述或通配符。条款键全局唯一，用大写 ASCII 字母、数字和连字符，
首字母为字母。每个定义在正文前单独放一行 `<a id="RELEASE-ONCE"></a>`。
跨页只链接，不在标题里重新定义。`SAFE-` 前缀专留给安全论证。
C1 至 C11 的唯一正文和锚点在 [Core 包内](../../crates/allocx-core/src/invariants.md#C1)，
对应页值为 `../crates/allocx-core/src/invariants.md`。其它页面不得复制定义。

第一次迁移用 `[carried]` 的 `"作用域" = ["条款键", ...]` 记录已核实且没有争议的
既有义务，初始头为 `carried:作用域`。其初始依赖可在 `[requires]` 按作用域声明。
这不是对旧草案的追认，也不是以后免评审加条款的通道。两表随首次切换冻结。
有争议的新增保证留在决策或待决清单中，不列入 `carried`，不拿提案号作为约束。

每个 `[[rfc]]` 含 `id`、`state`、`decision`，另按状态填写上面的审核字段。
每个 `[[rfc.change]]` 指定一个 `scope`，同一决议不重复。下列三种操作互斥：

| 操作 | 输入与效果 |
| --- | --- |
| `introduces = true` | 从未用过的作用域。`add` 为完整非空键集。 |
| `amends = "AX-编号:作用域"` | 指向**精确当前头**（也可为初始头）。`add`、`replace`、`drop` 互斥、合计非空；每个删除键在 `retire` 给理由。不变的键保留原始出处。不能删空作用域。 |
| `supersedes = "AX-编号:作用域"` | 指向精确当前头。`result` 给全部替代键；旧键逐个落到 `redirect` 或 `retire`，不能两边都有。保留用原限定键自映射，转接用新限定键，退休写理由。结果为空时另填 `retire_scope` 理由并清除入站依赖。 |

`requires = ["另一作用域/条款键", ...]` 指向事务完成后的有效键。
修订不写此字段则继承，写入时按完整列表替换；整体取代时不继承。
普通导航不是依赖。每个事务都从同一份旧表读头，全部变更应用到临时表，再一次检查
新表的键、转接、依赖和环。分拆或合并时用同一事务退役旧作用域并建立新作用域。
退役的键、作用域不得复用；C1 至 C11 不得退役。两个补丁若引用同一旧头，
后提交的必须先更新基线并复核，不能靠调整文件顺序改变已采用决议。

下面只示范变更单元，不是批准记录。假设原有 `engine.tail` 两键，
把 `TAIL-RESET` 的约束转给同一事务里新引入的条款：

```toml
[[rfc.change]]
scope = "engine.tail"
supersedes = "carried:engine.tail"
result = ["TAIL-LIVE"]
redirect = { TAIL-LIVE = "engine.tail/TAIL-LIVE", TAIL-RESET = "engine.scope/SCOPE-RESET" }

[[rfc.change]]
scope = "engine.scope"
introduces = true
add = ["SCOPE-RESET"]
requires = ["engine.tail/TAIL-LIVE"]
```

## 状态和证据的最小单元

每个 workspace 成员（包括未发布的工具包）对应 `status/包名.md` 一页。
说明包用途、默认特性、直接依赖与发布设置。操作族按可见路径、配置、
前置条件、失败后归属与成熟度拆分。以下是两张表的固定表头，数据行首尾都用
竖线，单元格内的竖线写成 `\|`，两表之间留空行。

```text
| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| evidence_id | source | kind | target | command | revision | result |
```

- `api_id`、`evidence_id` 分别页内唯一。`path` 写定义与可达路径；
  `cfg` 说明 feature 和目标。`contract` 写操作限制、所有权和错误结果。
  `implementation` 取 `present / partial / absent / removed`；
  `exposure` 取 `exported / not-exported / compile-error / unknown`；
  `maturity` 取 `unspecified / experimental / supported / deprecated / n/a`。
  缺失、退役和配置不导出是三件事，原因写在对应行。
- `evidence` 指本页证据，不能为空。`clause` 引现行键或 `scope/KEY`；
  `safety` 引安全页的显式 `SAFE-*` 锚点。多项用逗号分隔。
  条款或证明不适用时可写 `n/a` 并解释。
  没有状态行直接对应的纯架构条款，在登记表 `[architecture]` 逐键给理由。
- `source` 写仓库相对源码位置，例如 `crates/allocx-core/src/contracts.rs:37`。
  `kind` 取 `source-only / compile / compile-fail / native / emulated / model / miri / packaged`，
  `result` 取 `pass / fail / skipped / unknown`。只读源码用 `source-only`、
  命令 `n/a`、结果 `unknown`。本地与公开 Git 的等价快照见[证据基线](evidence-bases.md)。实跑结果标明目标、命令和被测提交
  `revision`（至少七位十六进制，优先完整 SHA）。交叉编译或模拟不能替代原生。
  引用过去的实测必须保留原版本和范围，不换成新树的提交号。

## 校验与复核

[来源表](legacy-map.toml) 的 `base_commit` 和每个 `source` 的 `path`、`blob`、
`lines` 固定旧输入。`source.section` 以原始标题首行 `line` 为起点，到下一标题前
或文件末尾。`reason` 说明 `retain / narrow / supersede / retire / history / unresolved`
的理由，`target` 为相对 `docs/` 的路径（可带锚点）或路径数组。
仅退休、历史项可不列目标。未决项须定位待决清单。查原文用
`git show <完整提交>:<仓库相对路径>`，历史文件不作为本地依赖。

从仓库根执行，Python 3.11+，只读，Git 和 Cargo 无需访问网络：

```sh
python3 scripts/check-docs.py --self-test
python3 scripts/check-docs.py --check-history
python3 scripts/check-docs.py
python3 scripts/check-docs.py --rustdoc "$CARGO_TARGET_DIR/doc/allocx_core"
```

- 所有输入必须已由 Git 跟踪。`--candidate` 只预检替代稿，允许同位置原始旧稿和
  已知旧入链共存、显式未决、待补架构归属。它仍检查条款唯一性、依赖图、包覆盖、
  状态和本地引用。**候选成功不是切换成功**。默认严格模式拒绝上述遗留。
- `--check-history` 需要本地具备冻结提交，按原始 Git 对象复查文件、标题、行号与
  blob。浅克隆以冻结的来源坐标摘要比对全部 20 份文件、514 处标题起点，不依赖旧对象。`--rustdoc` 读取预先生成的 HTML，
  在默认和全特性构建下分别验证 Core 实际目标和六条链接。还应单独进行解包构建与外部调用验证。
- `--clauses` 打印键、最后修改该键的版本和正文 SHA-256。后续变更用
  `--base <有登记表的完整基线提交>` 复核历史。正文变更须登记修订或取代。
  纯编辑性改正用 `[[editorial]]` 登记 `key`、`before`、`after` 与 `review`，
  保存前后摘要和非语义判断依据。评审者核对语义、受影响的依赖方和测试，不只看摘要。
- 检查器只识别约定的 Markdown 表、显式锚点及普通本地链接。它不执行表内命令，
  不重建全部 Rust 导出，也不以字符串匹配证明目标支持、无泄漏或无未定义行为。
  遇到动态生成的路径、复杂条件或重导出，以实际构建产物、独立调用样例和人工复核补足。

## 如何读旧文的关系

[来源映射](legacy-map.toml)只登记旧 Git 位置和处置，不重建未经证实的批准顺序。
其中 R6 对 R2 第 8 节、R4 第 6–7 节是**部分替代**：来源契约并未整体过期，
应分别沿引擎状态和完整租约的去向查证。R8 对 R1、R3、R5 的改动跨三个主题，
分别涉及域证明、容器转接与同步端点。上述说法是迁移解释，不是给旧文件补签
`amends` / `supersedes`。新制度的正式边只出现在登记表中。
