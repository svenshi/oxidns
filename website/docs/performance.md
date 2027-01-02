---
title: 性能与内存调优
---

OxiDNS 的默认配置足以应对大多数家庭、路由器和服务器部署。遇到具体瓶颈时，挑选对应的小节，每次只调整一个参数。用相同的查询负载比较调整前后的效果。

## UDP 接收并发

**UDP 吞吐量受限，CPU 仍有余量**时，可以增加 [`udp_server` 的 `args.workers`](plugin-reference/server/datagram-stream.mdx#workers)。Linux 默认按可用 CPU 数选择 1～8 个接收循环。以 4 核主机为例，可以从 4 个试到 6 个，再比较吞吐量和尾延迟。

每个 worker 使用独立的 socket。多个 worker 需要系统支持 `SO_REUSEPORT`。如果前置转发器始终使用同一个源端口，流量可能集中在一个 socket 上，增加 worker 的收益有限。

## UDP 缓冲区

**短时流量高峰出现丢包**时，可将 [`args.socket_buffer_size`](plugin-reference/server/datagram-stream.mdx#socket_buffer_size) 从默认的 `128kb` 调到 `256kb`，必要时再试 `512kb`。这个值分别用于每个 worker 的收发缓冲区，实际大小受系统上限约束。

缓冲区越大，越能吸收短时突发。持续过载时，更多请求会排队，尾延迟也可能升高。

## 运行时线程

[`runtime.worker_threads`](configuration/global.md#runtime) 默认取系统可用并行度，所有监听器和插件共享这些线程。**低流量设备需要节省内存**时，可以试设为 1 或 2。调整后重启进程，观察高峰期延迟。

## 缓存容量

**热门域名反复触发上游查询**，且缓存条目数经常接近上限时，可以将 [`cache` 的 `args.size`](plugin-reference/executor/resolution.mdx#cache) 从默认的 1,024 条增至 4,096 条。若命中率变化很小，保留较小容量即可。

## 缓存命中后提前结束

**缓存命中后仍在转发**时，可在缓存后用 `has_resp` 配合 `accept`，或在 `cache` 的 `args` 中设置 `short_circuit: true`。如果后续还有响应改写或记录步骤，先确认哪些步骤需要继续执行。不同客户端采用不同解析策略时，先分流再查各自的缓存。

## 过期缓存

**上游偶尔变慢，且业务允许短时间使用旧地址**时，可试用 `lazy_cache_ttl: 120`。以原始 TTL 为 60 秒的正响应为例，第 60～120 秒之间可以返回旧响应并在后台刷新。原始 TTL 已达 120 秒时没有额外窗口。stale 回包的 TTL 由 `stale_response_ttl` 控制，默认 30 秒，让客户端很快回查拿到刷新后的答案。

## 上游连接复用

**TCP、DoT 或 DoH 空闲后的首个查询较慢**时，可把 [`forward` 上游](plugin-reference/executor/resolution.mdx#forward) 的 `idle_timeout` 从 10 秒调到 30 秒。需要预热连接时可设 `min_conns: 1`。低频使用的上游通常保留默认值 `0`，节省连接资源。

## TCP 与 DoT 流水线

**同一个上游有大量并发查询**时，可以通过 `enable_pipeline: true` 在一条 TCP 或 DoT 连接上并发发送请求。先用 [`oxidns probe upstream`](cli/runtime.md#probe-upstream) 探测目标，结果为 `supported` 时再开启。

## 多上游并发与主备切换

**多个上游的解析策略一致，但偶尔有一个响应很慢**时，可把 `forward` 的 `concurrent` 从 1 调到 2。每次转发最多发起两次查询，带宽和上游负载也会增加。

如果希望平时只用主上游，可用 [`fallback`](plugin-reference/executor/control-flow.mdx#fallback)，按主上游的正常延迟设置 `threshold`。默认情况下，主路径失败或达到阈值时才启动备用路径。

## 规则匹配

**规则集较大或多条策略共用同一份名单**时，优先用 [`domain_set`](plugin-reference/provider/domain.mdx#domain_set) 的 `full:` 匹配单个名称，用 `domain:` 匹配域名及其子域。通过 `sets` 引用共享规则集，避免重复编译。同一条规则有多个条件时，可先用 `qtype` 等简单条件缩小匹配范围。

## 规则重载

**更新订阅时内存明显升高**，通常要给新旧规则集同时驻留预留空间。只更新规则文件时，优先用 [`reload_provider`](plugin-reference/executor/maintenance.mdx#reload_provider) 定向刷新，错开多个大列表的更新时间。

## 日志与查询记录

**开启查询记录后内存或磁盘压力增加**时，日常日志保持 `info`，按需启用逐条查询摘要。使用 [`query_recorder`](plugin-reference/executor/observability.mdx#query_recorder) 时，可将 `memory_tail` 从 1,024 降到 256，减少实时回放占用。历史查询影响服务时，可将 `reader_concurrency` 从 2 降到 1。

## 内存分配器

64 位 Linux 上，所有常规 bundle 默认使用 mimalloc，关闭透明大页（THP），空闲页回收延迟为 100 毫秒。其他支持 mimalloc 的平台沿用原生参数。32 位和 MSVC 构建使用系统分配器，`hotpath-alloc` 构建由分析器接管。

通过服务环境变量设置 `OXIDNS_ALLOCATOR=mimalloc` 或 `OXIDNS_ALLOCATOR=system`。使用 mimalloc 时，显式设置的 `MIMALLOC_*` 参数优先于默认值。修改后需要重启进程。启动日志中的 `allocator` 字段显示当前选择。

## 内存优先

**OpenWrt 或小内存容器**建议先保留 Linux 默认组合。默认值为 `MIMALLOC_ALLOW_THP=0` 和 `MIMALLOC_PURGE_DELAY=100`。内存依然紧张时，可将 `MIMALLOC_PURGE_DELAY` 降至 `10`，或单独尝试 `OXIDNS_ALLOCATOR=system`。留意规则重载时的内存峰值和尾延迟。

## 吞吐与低延迟优先

**内存充足，希望降低高并发下的查询延迟**时，可设 `MIMALLOC_ALLOW_THP=1`，保留 `MIMALLOC_PURGE_DELAY=100`。在 Intel N100 上使用约 41 万条域名规则测试时，开启 THP 后，约 5 万 QPS 下的 P99 从 0.99 毫秒降至 0.74 毫秒，稳态内存从 88 MiB 增至 112 MiB，吞吐量接近。频繁重载规则时，还要关注重载期间的 P99.9。
