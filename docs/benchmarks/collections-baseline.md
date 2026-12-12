# Collections benchmark baseline

本报告与原始日志均由用户于 2026-12-04 执行的 `taskset -c 0 cargo bench -p allocx --bench collections --all-features > /tmp/collections-acceptance.log` 更新。本轮只读取已生成的日志，没有重跑基准；旧的配对样本、汇总和结论已从工作区基准文件中替换。逐项配对记录及 profile 数据见 [collections-baseline.log](collections-baseline.log)。

**数据用途：阶段 0 的完整规模诊断与覆盖基线。** 日志确认 `benchmark_diagnostics=enabled`；按计划，`--all-features` 编译了 B-tree 结构计数器，因此计时结果不作为正式 1.05 性能门槛结论。下表保留 harness 根据配对 bootstrap 区间输出的标签，标签只描述这次插桩运行。

## 运行环境

| 项目 | 值 |
| --- | --- |
| suites | vec;string;deque;linked-list;binary-heap;rc;arc;btree;box;cow;profile |
| benchmark_diagnostics | enabled |
| rustc | 1.100.1 |
| cargo | cargo 1.100.1 (3acc79c0c 2026-11-05) |
| target | x86_64-unknown-linux-gnu |
| os_kernel | Linux 7.3.5-xanmod1 |
| cpu | AMD Ryzen 9 7950X 16-Core Processor |
| affinity | 0 |
| cpu_pinning | single-cpu-affinity; use taskset -c <cpu> to pin a run |
| data_sizes | small=64;cache=8192;large=8388609 |
| last_level_cache_bytes | 33554432;large_key_input_bytes=33554436;source=/sys/devices/system/cpu/cpu0/cache |
| cache_key_input_bytes | 524288;cache working set uses an estimated 64 bytes per B-tree entry for labeling |
| seed | 0x4a6f792120261203 |
| allocator | System; allocx reports Release default helper and prefix-only System.realloc override with helper fallback for other ranges; std same-capability growth uses GlobalAlloc allocate/copy/deallocate; std native reference uses System.realloc |
| optimization | profile=bench;opt-level=3 (Cargo default);debug-assertions=false (Cargo default);codegen-units=default;lto=false (Cargo default);RUSTFLAGS=unset |
| order | one warmup per implementation; paired samples alternate std-first and allocx-first; bootstrap resamples=10000 |
| sample_policy | minimum=30; maximum=60; unresolved if paired-ratio 95% interval still includes 1.05 |
| short_workloads | paired sides use the same adaptive repetition count up to 512 to target at least 10000 ns per sample; reported duration is the fractional-ns average per operation |
| hardware_counters | unavailable; collect independently with perf stat when permitted; timing samples do not substitute for hardware counters |

## 覆盖与样本验收

本次包含 168 个配对 workload、5070 组配对样本；样本分布为 167 项 × 30 组, 1 项 × 60 组。另有 28 条 std native realloc 参考摘要。全套覆盖 11 个 workload 家族：`vec` 18, `string` 32, `vec-deque` 18, `linked-list` 4, `binary-heap` 12, `rc` 6, `arc` 8, `btree` 41, `btree-set` 21, `box` 3, `cow` 5.

profile 记录数量：`profile` 113、`profile-growth` 28、`profile-heap` 6、`profile-btree` 72、`profile-node-occupancy` 2、`profile-allocator` 1；总计 222 条，其中 `profile-allocator` 是 Slab/Classes 敏感性记录。

插桩运行的 harness 标签计数为：pass 70、fail 97、unresolved 1。它们不构成正式性能门槛的通过/失败统计。硬件计数器为 `unavailable; collect independently with perf stat when permitted; timing samples do not substitute for hardware counters`。

## 配对计时结果

时间单位为 ns；比率是每组 `allocx / std` 的中位数，区间为对配对比率进行 10,000 次 bootstrap 的 95% 区间。对于增长 workload，`std` 列指同能力 allocate/copy/deallocate shim；native realloc 另列。状态是本次插桩运行的 harness 原始标签，不应用作未插桩 1.05 门槛判定。

| Workload | 样本数 | std 中位数 | allocx 中位数 | 配对比率 | 95% 区间 | 插桩运行标签 |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `vec/push-growing/8192` | 30 | 3581.667 | 3523.333 | 0.981878 | 0.976852..0.986054 | pass |
| `vec/push-growing/8192/resize-override` | 30 | 3651.667 | 3303.333 | 0.903942 | 0.899545..0.908621 | pass |
| `vec/reserved-push/8192` | 30 | 3048.750 | 3041.375 | 0.997990 | 0.997495..0.999178 | pass |
| `vec/slice-append/8192` | 30 | 408.620 | 407.420 | 0.998038 | 0.993201..1.001479 | pass |
| `vec/slice-append/8192/resize-override` | 30 | 408.800 | 408.220 | 0.997559 | 0.993213..1.000054 | pass |
| `vec/insert-head/payload-1/8192` | 30 | 243.690 | 221.190 | 0.907362 | 0.905063..0.908824 | pass |
| `vec/insert-middle/payload-1/8192` | 30 | 129.545 | 113.896 | 0.880438 | 0.876204..0.884205 | pass |
| `vec/insert-tail/payload-1/8192` | 60 | 16.886 | 17.740 | 1.049147 | 1.043403..1.054754 | unresolved |
| `vec/remove-head/payload-1/8192` | 30 | 234.375 | 238.000 | 1.016094 | 1.013229..1.018092 | pass |
| `vec/remove-middle/payload-1/8192` | 30 | 121.131 | 121.315 | 0.997561 | 0.995607..1.000000 | pass |
| `vec/remove-tail/payload-1/8192` | 30 | 17.725 | 17.575 | 0.992511 | 0.988156..0.996678 | pass |
| `vec/insert-head/payload-32/8192` | 30 | 6417.750 | 6597.500 | 1.026798 | 1.024012..1.028219 | pass |
| `vec/insert-middle/payload-32/8192` | 30 | 3207.750 | 3273.750 | 1.021420 | 1.019805..1.022931 | pass |
| `vec/insert-tail/payload-32/8192` | 30 | 26.407 | 114.581 | 4.349353 | 4.313039..4.384439 | fail |
| `vec/remove-head/payload-32/8192` | 30 | 7028.000 | 6995.000 | 0.994318 | 0.992527..0.997900 | pass |
| `vec/remove-middle/payload-32/8192` | 30 | 3526.667 | 3513.333 | 0.995797 | 0.992424..0.998064 | pass |
| `vec/remove-tail/payload-32/8192` | 30 | 140.893 | 138.929 | 0.985376 | 0.978750..0.990962 | pass |
| `vec/clone/8192` | 30 | 377.000 | 432.000 | 1.146471 | 1.144948..1.152589 | fail |
| `string/ascii/append-growing/payload-1-chars-1-bytes/8192-chunks` | 30 | 21255.000 | 25755.500 | 1.212183 | 1.210910..1.213559 | fail |
| `string/ascii/append-growing/resize-override/payload-1-chars-1-bytes/8192-chunks` | 30 | 21175.500 | 30000.000 | 1.417383 | 1.416509..1.418107 | fail |
| `string/ascii/insert-head/payload-1-chars-1-bytes` | 30 | 61.800 | 62.500 | 1.009795 | 1.007258..1.015561 | pass |
| `string/ascii/remove-head/payload-1-chars-1-bytes` | 30 | 66.964 | 67.143 | 1.003997 | 1.000666..1.006729 | pass |
| `string/ascii/insert-middle/payload-1-chars-1-bytes` | 30 | 38.302 | 39.125 | 1.020298 | 1.014961..1.026060 | pass |
| `string/ascii/remove-middle/payload-1-chars-1-bytes` | 30 | 41.141 | 41.198 | 1.001463 | 1.000000..1.005857 | pass |
| `string/ascii/insert-tail/payload-1-chars-1-bytes` | 30 | 17.740 | 17.962 | 1.012449 | 1.009133..1.027276 | pass |
| `string/ascii/remove-tail/payload-1-chars-1-bytes` | 30 | 17.280 | 17.290 | 0.999425 | 0.995397..1.004622 | pass |
| `string/ascii/append-growing/payload-32-chars-32-bytes/256-chunks` | 30 | 730.000 | 905.000 | 1.234495 | 1.229676..1.244207 | fail |
| `string/ascii/append-growing/resize-override/payload-32-chars-32-bytes/256-chunks` | 30 | 734.545 | 959.545 | 1.308358 | 1.300456..1.317139 | fail |
| `string/ascii/insert-head/payload-32-chars-32-bytes` | 30 | 60.004 | 60.720 | 1.010688 | 1.008660..1.013314 | pass |
| `string/ascii/remove-head/payload-32-chars-32-bytes` | 30 | 1859.167 | 1850.833 | 0.999154 | 0.996874..1.001788 | pass |
| `string/ascii/insert-middle/payload-32-chars-32-bytes` | 30 | 37.249 | 37.338 | 1.001520 | 0.997526..1.006472 | pass |
| `string/ascii/remove-middle/payload-32-chars-32-bytes` | 30 | 1025.000 | 1013.050 | 0.988319 | 0.986341..0.990789 | pass |
| `string/ascii/insert-tail/payload-32-chars-32-bytes` | 30 | 17.640 | 17.920 | 1.013545 | 1.010214..1.016946 | pass |
| `string/ascii/remove-tail/payload-32-chars-32-bytes` | 30 | 117.143 | 116.259 | 0.996187 | 0.993128..0.998476 | pass |
| `string/multi-byte-utf8/append-growing/payload-1-chars-3-bytes/2730-chunks` | 30 | 7180.000 | 8680.000 | 1.208173 | 1.207118..1.210759 | fail |
| `string/multi-byte-utf8/append-growing/resize-override/payload-1-chars-3-bytes/2730-chunks` | 30 | 7187.500 | 10070.250 | 1.400730 | 1.399375..1.404573 | fail |
| `string/multi-byte-utf8/insert-head/payload-1-chars-3-bytes` | 30 | 61.717 | 62.657 | 1.014181 | 1.010198..1.020858 | pass |
| `string/multi-byte-utf8/remove-head/payload-1-chars-3-bytes` | 30 | 68.040 | 68.964 | 1.012934 | 1.011772..1.016519 | pass |
| `string/multi-byte-utf8/insert-middle/payload-1-chars-3-bytes` | 30 | 38.300 | 39.325 | 1.022150 | 1.016251..1.029373 | pass |
| `string/multi-byte-utf8/remove-middle/payload-1-chars-3-bytes` | 30 | 42.602 | 43.350 | 1.019228 | 1.012192..1.026797 | pass |
| `string/multi-byte-utf8/insert-tail/payload-1-chars-3-bytes` | 30 | 17.666 | 18.084 | 1.027760 | 1.017777..1.035868 | pass |
| `string/multi-byte-utf8/remove-tail/payload-1-chars-3-bytes` | 30 | 17.740 | 17.800 | 0.998881 | 0.994363..1.005640 | pass |
| `string/multi-byte-utf8/append-growing/payload-32-chars-96-bytes/85-chunks` | 30 | 374.643 | 460.393 | 1.231232 | 1.211611..1.238508 | fail |
| `string/multi-byte-utf8/append-growing/resize-override/payload-32-chars-96-bytes/85-chunks` | 30 | 377.500 | 428.056 | 1.130043 | 1.120349..1.146963 | fail |
| `string/multi-byte-utf8/insert-head/payload-32-chars-96-bytes` | 30 | 61.040 | 61.360 | 1.005236 | 1.003270..1.007818 | pass |
| `string/multi-byte-utf8/remove-head/payload-32-chars-96-bytes` | 30 | 1933.333 | 1895.833 | 0.981760 | 0.980155..0.981928 | pass |
| `string/multi-byte-utf8/insert-middle/payload-32-chars-96-bytes` | 30 | 37.703 | 38.050 | 1.007375 | 1.005256..1.015332 | pass |
| `string/multi-byte-utf8/remove-middle/payload-32-chars-96-bytes` | 30 | 1100.000 | 1102.222 | 1.002012 | 1.000500..1.005074 | pass |
| `string/multi-byte-utf8/insert-tail/payload-32-chars-96-bytes` | 30 | 17.920 | 18.142 | 1.012174 | 1.000000..1.024620 | pass |
| `string/multi-byte-utf8/remove-tail/payload-32-chars-96-bytes` | 30 | 180.238 | 177.988 | 0.985440 | 0.982850..0.989982 | pass |
| `vec-deque/push-front/8192` | 30 | 5265.000 | 5105.000 | 0.971932 | 0.964513..0.979467 | pass |
| `vec-deque/push-front/8192/resize-override-helper-fallback` | 30 | 5320.000 | 5135.000 | 0.964377 | 0.961484..0.967653 | pass |
| `vec-deque/pop-front/8192` | 30 | 8987.750 | 3033.875 | 0.337599 | 0.337408..0.337840 | pass |
| `vec-deque/reserved-push-front/8192` | 30 | 4688.333 | 4560.000 | 0.973720 | 0.972627..0.976054 | pass |
| `vec-deque/reserved-pop-front/8192` | 30 | 8992.500 | 3032.500 | 0.337225 | 0.337122..0.337319 | pass |
| `vec-deque/push-back/8192` | 30 | 4337.500 | 5160.000 | 1.188623 | 1.184803..1.192269 | fail |
| `vec-deque/push-back/8192/resize-override` | 30 | 4342.500 | 4855.250 | 1.118775 | 1.113532..1.121043 | fail |
| `vec-deque/pop-back/8192` | 30 | 1547.583 | 3010.000 | 1.944430 | 1.940955..1.950324 | fail |
| `vec-deque/reserved-push-back/8192` | 30 | 6310.250 | 5090.000 | 0.806353 | 0.736202..0.859328 | pass |
| `vec-deque/reserved-pop-back/8192` | 30 | 4502.500 | 3010.000 | 0.667296 | 0.666852..0.667590 | pass |
| `vec-deque/capacity-boundary/push/8-to-9` | 30 | 4890.000 | 5822.500 | 1.186108 | 1.179990..1.192227 | fail |
| `vec-deque/front-back-alternating/8192` | 30 | 41705.500 | 15860.000 | 0.380643 | 0.362097..0.571109 | pass |
| `vec-deque/wrapped-ring-growth/head-quarter/512-pushes` | 30 | 175.114 | 233.295 | 1.338963 | 1.321868..1.354180 | fail |
| `vec-deque/wrapped-ring-growth/head-quarter/512-pushes/resize-override-helper-fallback` | 30 | 175.710 | 199.410 | 1.135042 | 1.127844..1.149693 | fail |
| `vec-deque/wrapped-ring-growth/512-pushes` | 30 | 167.083 | 235.938 | 1.410479 | 1.395714..1.425157 | fail |
| `vec-deque/wrapped-ring-growth/512-pushes/resize-override-helper-fallback` | 30 | 169.479 | 215.729 | 1.255345 | 1.197505..1.273609 | fail |
| `vec-deque/wrapped-ring-growth/head-three-quarter/512-pushes` | 30 | 183.646 | 236.562 | 1.317044 | 1.291158..1.355644 | fail |
| `vec-deque/wrapped-ring-growth/head-three-quarter/512-pushes/resize-override-helper-fallback` | 30 | 185.400 | 226.610 | 1.223545 | 1.207247..1.244585 | fail |
| `linked-list/front-back-push/8192` | 30 | 51926.000 | 62470.500 | 1.201352 | 1.200500..1.201864 | fail |
| `linked-list/front-back-pop/8192` | 30 | 56255.000 | 55111.000 | 0.980180 | 0.979202..0.980856 | pass |
| `linked-list/iterate/8192` | 30 | 7055.000 | 6867.750 | 0.975142 | 0.973063..1.032608 | pass |
| `linked-list/clear/8192` | 30 | 53365.500 | 53705.500 | 1.007160 | 1.006261..1.007709 | pass |
| `binary-heap/ascending/push/8192` | 30 | 37611.000 | 96391.000 | 2.561206 | 2.554673..2.564197 | fail |
| `binary-heap/ascending/push/8192/resize-override` | 30 | 37781.000 | 95876.000 | 2.538395 | 2.537000..2.541229 | fail |
| `binary-heap/ascending/reserved-push/8192` | 30 | 28540.000 | 95481.000 | 3.342648 | 3.340392..3.348669 | fail |
| `binary-heap/ascending/pop/8192` | 30 | 127451.500 | 173617.000 | 1.359759 | 1.352070..1.375809 | fail |
| `binary-heap/reverse/push/8192` | 30 | 6587.750 | 21450.000 | 3.256155 | 3.242474..3.266262 | fail |
| `binary-heap/reverse/push/8192/resize-override` | 30 | 6630.000 | 21347.750 | 3.219455 | 3.213553..3.224528 | fail |
| `binary-heap/reverse/reserved-push/8192` | 30 | 5940.000 | 20965.000 | 3.531171 | 3.528662..3.538061 | fail |
| `binary-heap/reverse/pop/8192` | 30 | 130192.000 | 215972.500 | 1.656599 | 1.653314..1.663777 | fail |
| `binary-heap/random/push/8192` | 30 | 11070.000 | 47095.000 | 4.247730 | 3.788025..4.291193 | fail |
| `binary-heap/random/push/8192/resize-override` | 30 | 11150.000 | 46465.500 | 4.172854 | 4.114260..4.218991 | fail |
| `binary-heap/random/reserved-push/8192` | 30 | 15670.500 | 46580.500 | 2.977255 | 2.812006..3.023215 | fail |
| `binary-heap/random/pop/8192` | 30 | 144891.500 | 293633.500 | 2.027878 | 2.020786..2.034895 | fail |
| `rc/construction-drop/100000` | 30 | 532611.000 | 496260.500 | 0.930997 | 0.930524..0.934327 | pass |
| `rc/strong-clone-drop/100000` | 30 | 63735.500 | 55110.500 | 0.864615 | 0.864465..0.864764 | pass |
| `rc/strong-clone-drop-std-clone-vs-allocx-clone/100000` | 30 | 63726.000 | 55101.000 | 0.864734 | 0.864596..0.864838 | pass |
| `rc/weak-downgrade-drop/100000` | 30 | 48421.000 | 37521.000 | 0.774648 | 0.772646..0.780241 | pass |
| `rc/weak-clone-drop/100000` | 30 | 45950.000 | 37765.500 | 0.818589 | 0.818184..0.821906 | pass |
| `rc/weak-upgrade-drop/100000` | 30 | 55110.000 | 55100.500 | 0.999900 | 0.999628..1.000109 | pass |
| `arc/construction-drop/100000` | 30 | 534601.000 | 515400.500 | 0.965415 | 0.948695..0.965803 | pass |
| `arc/strong-clone-drop-std-clone-vs-try-clone/100000` | 30 | 231243.000 | 290878.000 | 1.259886 | 1.250745..1.265283 | fail |
| `arc/weak-downgrade-drop/100000` | 30 | 299298.000 | 284938.000 | 0.951082 | 0.950637..0.952111 | pass |
| `arc/weak-clone-drop/100000` | 30 | 262623.000 | 278908.000 | 1.061650 | 1.060777..1.062613 | fail |
| `arc/weak-upgrade-drop/100000` | 30 | 293233.000 | 297343.000 | 1.011723 | 1.010874..1.012573 | pass |
| `arc/strong-clone-drop-std-clone-vs-allocx-clone/100000` | 30 | 226887.500 | 286919.000 | 1.264099 | 1.249200..1.285424 | fail |
| `arc/concurrent-steady-state/2-workers/50000-ops-each` | 30 | 267828.000 | 331219.000 | 1.232633 | 1.224719..1.249487 | fail |
| `arc/concurrent-end-to-end/2-workers/50000-ops-each` | 30 | 295138.500 | 349994.000 | 1.193794 | 1.177635..1.208356 | fail |
| `btree/small/insert/ascending/64` | 30 | 1114.000 | 2090.100 | 1.869475 | 1.853464..1.895276 | fail |
| `btree-set/small/insert/ascending/64` | 30 | 1040.833 | 2044.250 | 1.950649 | 1.924058..1.977293 | fail |
| `btree/small/insert/reverse/64` | 30 | 1078.571 | 2125.714 | 1.972459 | 1.960760..1.984453 | fail |
| `btree-set/small/insert/reverse/64` | 30 | 1098.750 | 2099.375 | 1.912372 | 1.895909..1.928014 | fail |
| `btree/small/insert/random/64` | 30 | 1118.000 | 2048.000 | 1.833761 | 1.814681..1.848375 | fail |
| `btree-set/small/insert/random/64` | 30 | 1040.000 | 2028.333 | 1.952047 | 1.941990..1.963111 | fail |
| `btree/small/lookup-hit/64` | 30 | 268.000 | 286.000 | 1.071295 | 1.067164..1.075047 | fail |
| `btree-set/small/lookup-hit/64` | 30 | 245.455 | 281.818 | 1.149287 | 1.140223..1.160755 | fail |
| `btree/small/lookup-miss/64` | 30 | 515.477 | 377.273 | 0.735825 | 0.733348..0.738567 | pass |
| `btree-set/small/lookup-miss/64` | 30 | 280.707 | 383.621 | 1.365676 | 1.343566..1.377087 | fail |
| `btree/small/remove-sequential/64` | 30 | 705.833 | 2123.417 | 3.001179 | 2.982227..3.034448 | fail |
| `btree-set/small/remove-sequential/64` | 30 | 573.750 | 2265.000 | 3.980320 | 3.885776..4.032139 | fail |
| `btree/small/remove-random/64` | 30 | 1018.750 | 2238.750 | 2.195075 | 2.156553..2.211111 | fail |
| `btree-set/small/remove-random/64` | 30 | 727.500 | 2143.750 | 2.902066 | 2.873902..2.987688 | fail |
| `btree/cache-resident/insert/ascending/8192` | 30 | 250817.500 | 353864.000 | 1.426210 | 1.396617..1.476236 | fail |
| `btree-set/cache-resident/insert/ascending/8192` | 30 | 237028.000 | 325329.000 | 1.369193 | 1.353900..1.379085 | fail |
| `btree/cache-resident/insert/reverse/8192` | 30 | 175612.000 | 321149.000 | 1.843726 | 1.805206..1.848295 | fail |
| `btree-set/cache-resident/insert/reverse/8192` | 30 | 154067.000 | 296723.500 | 1.916642 | 1.889036..1.958602 | fail |
| `btree/cache-resident/insert/random/8192` | 30 | 390579.500 | 620802.000 | 1.586679 | 1.577966..1.603375 | fail |
| `btree-set/cache-resident/insert/random/8192` | 30 | 366294.000 | 594001.500 | 1.620660 | 1.611126..1.635250 | fail |
| `btree/cache-resident/lookup-hit/8192` | 30 | 173292.000 | 219638.000 | 1.265622 | 1.253214..1.273758 | fail |
| `btree-set/cache-resident/lookup-hit/8192` | 30 | 163931.500 | 208862.000 | 1.279591 | 1.265174..1.303048 | fail |
| `btree/cache-resident/lookup-miss/8192` | 30 | 126536.000 | 119556.000 | 0.943885 | 0.942479..0.946168 | pass |
| `btree-set/cache-resident/lookup-miss/8192` | 30 | 100711.000 | 118741.500 | 1.190632 | 1.173906..1.199022 | fail |
| `btree/cache-resident/remove-sequential/8192` | 30 | 121611.500 | 295138.000 | 2.423989 | 2.399937..2.452472 | fail |
| `btree-set/cache-resident/remove-sequential/8192` | 30 | 104166.000 | 262848.000 | 2.533811 | 2.479079..2.565446 | fail |
| `btree/cache-resident/remove-random/8192` | 30 | 431665.000 | 643443.000 | 1.480493 | 1.472028..1.493160 | fail |
| `btree-set/cache-resident/remove-random/8192` | 30 | 344779.000 | 616977.000 | 1.782609 | 1.778831..1.794522 | fail |
| `btree/larger-than-llc/insert/ascending/8388609` | 30 | 368396483.500 | 524782085.500 | 1.428038 | 1.424290..1.430870 | fail |
| `btree-set/larger-than-llc/insert/ascending/8388609` | 30 | 351851197.000 | 494852809.500 | 1.398679 | 1.288804..1.438476 | fail |
| `btree/larger-than-llc/insert/reverse/8388609` | 30 | 180183591.500 | 373807271.000 | 2.085705 | 2.040409..2.105692 | fail |
| `btree-set/larger-than-llc/insert/reverse/8388609` | 30 | 168671861.500 | 361442954.500 | 2.146163 | 2.123642..2.168040 | fail |
| `btree/larger-than-llc/insert/random/8388609` | 30 | 1475360182.000 | 1740793695.000 | 1.181187 | 1.171264..1.189760 | fail |
| `btree-set/larger-than-llc/insert/random/8388609` | 30 | 1246964052.000 | 1530923504.500 | 1.210151 | 1.192705..1.253650 | fail |
| `btree/larger-than-llc/lookup-hit/8388609` | 30 | 205387237.000 | 276566873.500 | 1.346527 | 1.345177..1.348448 | fail |
| `btree-set/larger-than-llc/lookup-hit/8388609` | 30 | 209782019.000 | 299424725.000 | 1.429871 | 1.426335..1.431923 | fail |
| `btree/larger-than-llc/lookup-miss/8388609` | 30 | 253948169.500 | 253464581.500 | 0.998009 | 0.997696..0.998947 | pass |
| `btree-set/larger-than-llc/lookup-miss/8388609` | 30 | 153127457.000 | 252209950.500 | 1.648151 | 1.641116..1.653586 | fail |
| `btree/larger-than-llc/remove-sequential/8388609` | 30 | 155653848.000 | 388567818.000 | 2.498313 | 2.490370..2.509146 | fail |
| `btree-set/larger-than-llc/remove-sequential/8388609` | 30 | 130366802.000 | 385599094.500 | 2.897166 | 2.826226..2.958396 | fail |
| `btree/larger-than-llc/remove-random/8388609` | 30 | 1748605447.000 | 2159651458.000 | 1.234023 | 1.226670..1.246334 | fail |
| `btree-set/larger-than-llc/remove-random/8388609` | 30 | 1201205411.500 | 1905510435.000 | 1.584290 | 1.556795..1.603048 | fail |
| `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-ascending/8192` | 30 | 302948.500 | 404940.000 | 1.336163 | 1.329968..1.341012 | fail |
| `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/ascending/8192` | 30 | 152607.000 | 238313.000 | 1.558943 | 1.549333..1.568840 | fail |
| `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/ascending/8192` | 30 | 127271.500 | 152141.500 | 1.194179 | 1.192796..1.195507 | fail |
| `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-ascending/8192` | 30 | 254668.500 | 399460.000 | 1.568724 | 1.562515..1.581356 | fail |
| `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-ascending/8192` | 30 | 438465.500 | 781309.000 | 1.773320 | 1.767284..1.804758 | fail |
| `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-random/8192` | 30 | 469261.000 | 753164.500 | 1.600482 | 1.591665..1.617597 | fail |
| `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/8192` | 30 | 153742.000 | 234838.000 | 1.533185 | 1.508458..1.548623 | fail |
| `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/random/8192` | 30 | 127371.000 | 135796.500 | 1.065469 | 1.061986..1.067176 | fail |
| `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-random/8192` | 30 | 230238.000 | 425520.500 | 1.845944 | 1.833455..1.871571 | fail |
| `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-random/8192` | 30 | 428670.500 | 746399.500 | 1.739093 | 1.732289..1.746169 | fail |
| `btree/costly-ord/key-4-bytes/value-32-bytes/insert-ascending/8192` | 30 | 1347342.000 | 807700.000 | 0.598899 | 0.596954..0.600799 | pass |
| `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/ascending/8192` | 30 | 861700.500 | 615873.000 | 0.714762 | 0.712580..0.720630 | pass |
| `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/ascending/8192` | 30 | 1182635.000 | 628613.000 | 0.533243 | 0.529764..0.533390 | pass |
| `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-ascending/8192` | 30 | 365069.500 | 934916.500 | 2.555663 | 2.545291..2.573275 | fail |
| `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-ascending/8192` | 30 | 992327.000 | 972407.000 | 0.979442 | 0.976267..0.982918 | pass |
| `btree/costly-ord/key-4-bytes/value-32-bytes/insert-random/8192` | 30 | 1023498.000 | 963812.000 | 0.941925 | 0.940217..0.948533 | pass |
| `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/8192` | 30 | 866361.000 | 636463.000 | 0.733543 | 0.731602..0.736267 | pass |
| `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/random/8192` | 30 | 1186884.500 | 545337.000 | 0.458715 | 0.457865..0.460889 | pass |
| `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-random/8192` | 30 | 361514.500 | 881196.000 | 2.442461 | 2.409861..2.463806 | fail |
| `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-random/8192` | 30 | 995092.500 | 945772.000 | 0.949804 | 0.946418..0.952086 | pass |
| `box/construct-drop/u64/8192` | 30 | 38210.500 | 83831.000 | 2.193622 | 2.152708..2.240512 | fail |
| `box/construct-drop/over-aligned/8192` | 30 | 7540.000 | 64983.000 | 8.601689 | 8.596324..8.606360 | fail |
| `box/construct-drop/zst/8192` | 30 | 1520.000 | 7520.143 | 4.947368 | 4.946523..4.947462 | fail |
| `cow/borrowed-read/str/8192` | 30 | 3000.000 | 3380.000 | 1.126566 | 1.125860..1.127765 | fail |
| `cow/borrowed-read/slice/8192` | 30 | 3001.429 | 3380.000 | 1.125541 | 1.124703..1.125896 | fail |
| `cow/first-owning/str/8192` | 30 | 56876.000 | 190192.000 | 3.344507 | 3.339578..3.371854 | fail |
| `cow/first-owning/slice/8192` | 30 | 55645.500 | 685658.500 | 12.393687 | 12.308997..12.649594 | fail |
| `cow/owned-read-write/str/8192` | 30 | 21.647 | 143.177 | 6.614247 | 6.603591..6.620776 | fail |

## std 原生 realloc 参考

这些记录只比较 std 的 native `System.realloc` 路径，不进入同能力配对门槛。

| Workload | 参考路径 | 样本数 | 中位数 (ns) | MAD (ns) |
| --- | --- | ---: | ---: | ---: |
| `vec/push-growing/8192` | `std-native-realloc` | 30 | 3210.333 | 30.333 |
| `vec/push-growing/8192/resize-override` | `std-native-realloc` | 30 | 3335.000 | 28.500 |
| `vec/slice-append/8192` | `std-native-realloc` | 30 | 409.400 | 2.200 |
| `vec/slice-append/8192/resize-override` | `std-native-realloc` | 30 | 409.420 | 1.780 |
| `string/ascii/append-growing/payload-1-chars-1-bytes/8192-chunks` | `std-native-realloc` | 30 | 21185.000 | 30.000 |
| `string/ascii/append-growing/resize-override/payload-1-chars-1-bytes/8192-chunks` | `std-native-realloc` | 30 | 21060.500 | 19.500 |
| `string/ascii/append-growing/payload-32-chars-32-bytes/256-chunks` | `std-native-realloc` | 30 | 696.364 | 2.727 |
| `string/ascii/append-growing/resize-override/payload-32-chars-32-bytes/256-chunks` | `std-native-realloc` | 30 | 697.273 | 5.455 |
| `string/multi-byte-utf8/append-growing/payload-1-chars-3-bytes/2730-chunks` | `std-native-realloc` | 30 | 7110.000 | 10.000 |
| `string/multi-byte-utf8/append-growing/resize-override/payload-1-chars-3-bytes/2730-chunks` | `std-native-realloc` | 30 | 7105.250 | 9.750 |
| `string/multi-byte-utf8/append-growing/payload-32-chars-96-bytes/85-chunks` | `std-native-realloc` | 30 | 320.786 | 2.929 |
| `string/multi-byte-utf8/append-growing/resize-override/payload-32-chars-96-bytes/85-chunks` | `std-native-realloc` | 30 | 327.778 | 2.472 |
| `vec-deque/push-front/8192` | `std-native-realloc` | 30 | 5037.500 | 24.750 |
| `vec-deque/push-front/8192/resize-override-helper-fallback` | `std-native-realloc` | 30 | 5075.000 | 20.000 |
| `vec-deque/push-back/8192` | `std-native-realloc` | 30 | 4080.250 | 10.250 |
| `vec-deque/push-back/8192/resize-override` | `std-native-realloc` | 30 | 4075.000 | 15.000 |
| `vec-deque/wrapped-ring-growth/head-quarter/512-pushes` | `std-native-realloc` | 30 | 173.648 | 1.932 |
| `vec-deque/wrapped-ring-growth/head-quarter/512-pushes/resize-override-helper-fallback` | `std-native-realloc` | 30 | 173.600 | 1.910 |
| `vec-deque/wrapped-ring-growth/512-pushes` | `std-native-realloc` | 30 | 170.323 | 1.135 |
| `vec-deque/wrapped-ring-growth/512-pushes/resize-override-helper-fallback` | `std-native-realloc` | 30 | 169.479 | 0.938 |
| `vec-deque/wrapped-ring-growth/head-three-quarter/512-pushes` | `std-native-realloc` | 30 | 170.938 | 2.500 |
| `vec-deque/wrapped-ring-growth/head-three-quarter/512-pushes/resize-override-helper-fallback` | `std-native-realloc` | 30 | 176.100 | 2.800 |
| `binary-heap/ascending/push/8192` | `std-native-realloc` | 30 | 37405.000 | 195.000 |
| `binary-heap/ascending/push/8192/resize-override` | `std-native-realloc` | 30 | 37605.000 | 145.500 |
| `binary-heap/reverse/push/8192` | `std-native-realloc` | 30 | 6287.500 | 27.500 |
| `binary-heap/reverse/push/8192/resize-override` | `std-native-realloc` | 30 | 6295.250 | 10.250 |
| `binary-heap/random/push/8192` | `std-native-realloc` | 30 | 10795.500 | 80.000 |
| `binary-heap/random/push/8192/resize-override` | `std-native-realloc` | 30 | 10910.000 | 100.000 |

## Profile 口径与限制

- `profile-growth` 记录容量序列、range 数估算、迁移字节估算和分配统计；`profile-btree` 记录 key/value 字节、比较次数、节点分配、请求字节、占用估算及插入/删除结构变化；`profile-heap` 记录 push/pop 比较数。
- `moved_bytes_estimate` 根据观察到的指针变化推算，不是硬件 copy counter；resize helper 的内部 copy 不会由全局 allocator 统计器直接计量。`range_count_estimate` 也不是硬件计数。
- VecDeque 前端 resize 对照和所有 wrapped-ring resize 对照均按实际路径标为 `helper-fallback`。它们不能被解释为完整 ranges resize override 的计时。
- Slab/Classes profile 单独记录 requested bytes、slot slack、未使用 slot、页 metadata padding 和 trim 前后留存；allocator 与 std 全局路径不同，不纳入 1.05 比较。
- 捕获的 `profile-allocator` 原始行中，`allocations=512` 表示被测 Box 数，后一个 `allocations=10` 是上游全局 allocator 的请求次数，字段名重复。源码现已将前者命名为 `boxed_values`；原始捕获保持原样以保留用户提供的数据。

## 结论

该日志作为阶段 0 的新完整规模诊断基线，覆盖全部 168 个 workload；旧基准样本已被替换。harness 和覆盖验收通过。由于本次启用了 B-tree diagnostics，当前 70/97/1 个 harness 标签仅反映插桩运行，不能据此宣称标准 1.05 性能门槛通过或失败。后续算法判断须遵循计划中的未插桩计时与独立 profile 规则。

## B+ 节点与析构优化的独立候选筛选

此筛选关闭 diagnostics，使用 CPU 0 固定、30 样本及 8192 项 cache-resident 数据集，对 B+ fanout/叶容量和析构路径优化前后各 85 项 workload 做三方配对计时。8192 项的估算 key 工作集为 512 KiB，小于该 CPU 的 32 MiB LLC；这些结果不进入上面的 168 项诊断基线，也不构成大于 LLC 的完整性能 gate。B+ 专项原始日志已从仓库清理；本节只保留结论摘要。

64 位内部节点请求布局从 1040 字节降为 1024 字节，叶容量从 63 项升至 64 项。85 项里 49 项的 `B+ / std` 配对中位数比率下降、36 项上升，跨项变化均值为 +0.08%；通过/失败/未决状态仍为 43/40/2。Map `clear` 比率区间由 0.041268–0.041782 降为 0.039612–0.040251，Set cache-resident 顺序删除比率由 1.551185 升至 1.693772。完整 gate 尚未通过。
