# allocx-regex：显式分配域的 UTF-8 匹配

实验性叶包；默认无 feature、no_std、禁止 unsafe。运行依赖只有 allocx-vec 与 allocx-core；启用门面 regex 不会选全局分配器。工作区版本保持不变；此实验性接口允许不兼容变更。

## 语言与调用

输入模式和文本是 UTF-8；输出为原文半开字节范围，不规范化或大小写折叠。支持字面标量、拼接、左优先选择、点（除 LF）、全文首尾锚点、类与标量范围/否定，以及 ASCII 的 \d、\s、\w 与大写补集。\s 是 09–0D 和 20。量词支持 ?、*、+、{m}、{m,n}、{m,} 及其惰性版本。允许空模式和空组，不允许隐式空分支；括号默认为捕获，(?:…) 不捕获，(?P<name>…) 与 (?<name>…) 使用不重复的 ASCII 标识符。\xNN 表示 U+00NN 标量（不是原始字节），\u{…} 拒绝代理区和大于 U+10FFFF 的值；类内外规则一致。非转义的孤立 } 不再被当作字面量。直接量化断言非法，但允许量化包含断言的捕获组。分组重复取胜出路径中最后一次参与位置。没有回溯引用、环视、Unicode 属性、集合运算、字节模式、序列化程序或 Unicode 大小写折叠。

编译可用 `CompileLimits::require_scratch(mode, max_bytes)` 限制发布，或先取 `scratch_layout(mode)` 的 frontiers、pending、visited 与寄存器字节，按调用者的读者数决定是否准备。随后按 `Scratch::try_new_in(layout, domain, PrepareLimits::default())` 签发一次精确请求。程序、临时与查询域可重合，不要求 Clone、Default 或全局堆。

按需要调用 `try_is_match`、`try_find` 或 `try_captures`；各自的 `*_at` 统一接收 `SearchInput::at(text, start)`，起点必须是标量边界，不重定义 ^。旧 `try_find_at(text,n,…)` 需更新。组 0 是全部命中，None 是未参与，Some(i..i) 是参与且为空。失败不提交任何捕获，超出要求的输出尾部不改。排序后的名字用二分查找组号；`group_name` 按组号反查为线性，`capture_names()` 无分配地按源顺序枚举，含 group0 的 None。完全位于 {0} 下的名字保留，但不会参与；全局语法解析结束后才按名字判断重复，因此后续语法错可以先于重名错误返回。

`try_find_iter` 首个错误后终止，`find_cursor` 才能重试；后者绑定程序和原文，按实际需要接受工作区和可显式补给的 Work。成功推进或确认结束后才提交位置；错误保留本次起点而非指令断点，已付工作不退。空匹配后前进一个标量，EOF 空匹配只交付一次；保留本库 a* / a 的 0..1、1..1 轨迹。示例见[包的 README](../../crates/allocx-regex/README.md)。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| regex.compile | Regex::try_compile_in / CompileLimits / ProgramStats | 基础 | 独立程序域和编译域；终检后才发布；明确区分语法、未支持、结构限额和存储错误 | present | exported | experimental | SRC | CORE-RECOVERY | SAFE-REGEX |
| regex.search | try_is_match / try_find / try_captures / SearchInput / FindIter / FindCursor | 基础 | 先起点、再分支优先；独占工作区；预算耗尽不是未命中 | present | exported | experimental | SRC | n/a | SAFE-REGEX |
| regex.prepare | ScratchLayout / PrepareLimits / Scratch::try_new_in / Work | 基础 | 一块精确请求预算；暖查询不再申请；跨程序重新核对几何 | present | exported | experimental | SRC | CORE-REQUEST | SAFE-REGEX |

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| SRC | crates/allocx-regex/src/program.rs；crates/allocx-regex/src/scratch.rs | source-only | 源码 | n/a | 73b3d907963b4786931b978ce2dfce0f7b88a337 | unknown |

本轮对旧版的逐项配对计时、首版与参考引擎的四臂归因、精确请求空间与预算拒绝，见[基准与复测边界](../../crates/allocx-regex/benches/README.md)。
