---
title: Performance and memory tuning
---

OxiDNS defaults are sufficient for most home networks, routers, and servers. If you encounter a bottleneck, start with the relevant section below. Change one setting at a time and compare results under the same query load.

## UDP receive concurrency

**If UDP throughput stalls while CPU capacity is available**, increase [`args.workers` on `udp_server`](plugin-reference/server/datagram-stream.mdx#workers). Linux defaults to 1–8 receive loops based on available CPUs. On a four-core host, try increasing the count from four to six and compare throughput and tail latency.

Each worker has its own socket. Multiple workers require `SO_REUSEPORT). If a front-end forwarder always uses the same source port, traffic may concentrate on one socket, limiting the benefit of additional workers.

## UDP buffers

**If short traffic bursts cause packet loss**, try increasing [`args.socket_buffer_size`](plugin-reference/server/datagram-stream.mdx#socket_buffer_size) from the default `128kb` to `256kb`, then to `512kb` if needed. The setting applies to both send and receive buffers for each worker. System limits determine the effective size.

Larger buffers absorb bursts. During sustained overload, they can also increase queueing and tail latency.

## Runtime threads

[`runtime.worker_threads`](configuration/global.md#runtime) defaults to the available parallelism. All listeners and plugins share these threads. **To save memory on a low-traffic device**, try one or two threads. Restart the process and check latency at peak traffic.

## Cache capacity

**If popular names repeatedly reach the upstream** and the cache often fills up, try increasing [`args.size` on `cache`](plugin-reference/executor/resolution.mdx#cache) from the default 1,024 entries to 4,096. Keep the smaller cache if the hit rate barely changes.

## Stop after a cache hit

**If cache hits still trigger forwarding**, use `has_resp` with `accept` after the cache, or set `short_circuit: true` in the cache plugin's `args`. Check whether later steps still need to rewrite or record the response. For clients with different resolution policies, select the policy before consulting its cache.

## Serve stale responses

**If upstreams occasionally slow down and clients can tolerate an older address**, try `lazy_cache_ttl: 120`. For a positive response with a 60-second TTL, OxiDNS can serve the stale answer and refresh it in the background between seconds 60 and 120. An original TTL of 120 seconds leaves no additional stale window. The TTL of stale replies is controlled by `stale_response_ttl` and defaults to 30 seconds, so clients re-query soon and pick up the refreshed answer.

## Reuse upstream connections

**If the first TCP, DoT, or DoH query after an idle period is slow**, increase the [`forward` upstream](plugin-reference/executor/resolution.mdx#forward) `idle_timeout` from 10 to 30 seconds. Set `min_conns: 1` to keep a connection warm. For rarely used upstreams, the default of `0` saves connection resources.

## TCP and DoT pipelining

**If many queries reach the same upstream concurrently**, `enable_pipeline: true` allows multiple outstanding requests on one TCP or DoT connection. Check the target with [`oxidns probe upstream`](cli/runtime.md#probe-upstream) first. Enable pipelining only if the result is `supported`.

## Upstream concurrency and fallback

**If equivalent upstreams occasionally respond slowly**, try raising `concurrent` on `forward` from 1 to 2. Each forwarded query can generate two upstream requests, increasing bandwidth use and upstream load.

To favor a primary upstream, use [`fallback`](plugin-reference/executor/control-flow.mdx#fallback) and choose a `threshold` based on normal primary latency. By default, the backup starts when the primary fails or reaches the threshold.

## Rule matching

**For large or shared lists**, use [`domain_set`](plugin-reference/provider/domain.mdx#domain_set) with `full:` for a single name and `domain:` for a domain and its subdomains. Reference shared lists through `sets` to avoid compiling them repeatedly. When a rule has several conditions, put a simple filter such as `qtype` first to narrow the search.

## Rule reloads

**If memory spikes during subscription updates**, allow space for old and new rules to coexist. For rule file changes alone, use [`reload_provider`](plugin-reference/executor/maintenance.mdx#reload_provider) to refresh the relevant providers. Stagger updates to large lists.

## Logging and query recording

**If query logging increases memory or disk pressure**, keep the regular log level at `info` and enable per-query summaries only when needed. For [`query_recorder`](plugin-reference/executor/observability.mdx#query_recorder), reduce `memory_tail` from 1,024 to 256 to retain fewer records for live replay. If history queries affect DNS service, try lowering `reader_concurrency` from 2 to 1.

## Memory allocator

On 64-bit Linux, all regular bundles default to mimalloc with transparent huge pages (THP) disabled and a 100 ms delay before purging unused pages. Other supported platforms use native mimalloc defaults. 32-bit and MSVC builds use the system allocator. Builds with `hotpath-alloc` use the profiling allocator.

Set `OXIDNS_ALLOCATOR=mimalloc` or `OXIDNS_ALLOCATOR=system` in the service environment. Explicit `MIMALLOC_*` settings override the defaults when using mimalloc. Restart the process after changes. The startup log shows the selected allocator in the `allocator` field.

## Prioritize memory

**On OpenWrt or in memory-constrained containers**, start with the Linux defaults of `MIMALLOC_ALLOW_THP=0` and `MIMALLOC_PURGE_DELAY=100`. If memory is still tight, try lowering the delay to `10` or test `OXIDNS_ALLOCATOR=system` separately. Watch peak memory and tail latency during rule reloads.

## Prioritize throughput and low latency

**If memory is plentiful and latency under high concurrency matters**, try `MIMALLOC_ALLOW_THP=1` with `MIMALLOC_PURGE_DELAY=100`. In a test on an Intel N100 with about 410,000 domain rules, enabling THP reduced P99 from 0.99 to 0.74 ms at roughly 50,000 QPS. Steady RSS rose from 88 to 112 MiB, with similar throughput. If rules reload frequently, also check P99.9 during reloads.
