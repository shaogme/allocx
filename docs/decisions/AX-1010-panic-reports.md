# AX-1010：panic 适配器先清理，再报告可公开的失败原因

状态：**proposed**。此页是对 [COLL-ADAPTER](../spec/collection-common.md) 的修订建议，不代表维护者已批准。现行可恢复协议、精确请求与归还契约不变。实现及开关见 [Core 状态](../status/allocx-core.md)及[门面状态](../status/allocx.md)。

## 调用和所有权

适配器仅调用一次可恢复操作。成功不构造报告；失败只读取该错误和本次操作已经确定的事实，不重新调用用户比较、哈希、格式化或迭代。先把原因复制到不持有指针、票据或用户载荷的报告（站点是固定的静态操作名），然后正常销毁本次适配器拥有的拒绝值、分配器句柄、未交出去的部分结果及剩余迭代器，最后才发起库 panic。已有容器成功提交的前缀不回滚；可恢复入口仍依原契约交还所有权。如果用户的析构本身 panic，不改写该 panic，也不保证两个互相嵌套的用户 panic 可恢复。非库代码、panic hook、运行时和分配器是否分配不在保证内。

## 诊断边界

仅使用静态站点和有界数字/枚举。分配拒绝保留首末原因、后端码、类别并集和饱和计数的截断标识；字节、元素、位不可混用。格式化失败同时携带已提交的字节进度和原始原因，不披露内容。名称、键、值、指针和原始格式字符串均不由库格式化。报告不与错误一起借用，不把恢复值塞进 panic payload。标准文本供人诊断，不是机器可解析的 ABI；需要稳定错误契约时调用 try 方法。直接带 track_caller 的调用保留来源位置；动态调用、标准 trait 的适配或函数指针不承诺精确回到最终用户行。

## 破坏性迁移

默认及未打开 panic-api 的可恢复代码不变。Clone for PanicClone<T> 额外要求 T::Error 实现 DescribePanic；不要求载荷或错误实现 Debug/Display，普通 TryClone 不加 bound。外部错误可映射到自有数值代码：

~~~rust
use allocx::core::panic_report::{DescribePanic, PanicCause};

struct LocalFailure;
impl DescribePanic for LocalFailure {
    fn panic_cause(&self) -> PanicCause {
        PanicCause::external(12, 34)
    }
}
~~~

外部 crate 同时拥有错误和 TryClone 实现时，在本地 newtype 实现 TryClone，将其错误包在本地类型中并实现投影，或继续使用可恢复入口。库的内建投影与报告格式化不申请内存；用户投影可以执行任意 Rust 代码，库不把其纯度当作安全前提。没有向其他叶包传播 panic-api 的隐式边。没有通用的有损默认映射，也没有更改版本号。
