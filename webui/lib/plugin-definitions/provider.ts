/*
 * SPDX-FileCopyrightText: 2026 Sven Shi
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

import type { PluginKindDefinition } from "./shared";
import { stringArrayField } from "./shared";

export const providerPluginDefinitions: PluginKindDefinition[] = [
  {
    kind: "domain_set",
    type: "provider",
    name: "Domain Set",
    description: "高性能域名规则集合，可被 qname、cname 等引用",
    icon: "List",
    configSchema: [
      stringArrayField(
        "exps",
        "内联域名规则",
        "full:login.example.com\ndomain:example.com\nkeyword:cdn\nregexp:^api[0-9]+\\.example\\.net$",
        false,
        "定义内联域名表达式列表。",
      ),
      stringArrayField(
        "files",
        "域名规则文件",
        "/etc/oxidns/domains.txt",
        false,
        "指定外部规则文件路径列表。",
      ),
      stringArrayField(
        "sets",
        "下游 Provider",
        "shared_domains\nshared_geosite",
        false,
        "引用其它具备域名匹配能力的 provider。",
        {
          type: "reference",
          label: "引用 provider",
          referenceTypes: ["provider"],
          referencePrefix: "",
          example: "shared_domains",
        },
      ),
    ],
  },
  {
    kind: "dynamic_domain_set",
    type: "provider",
    name: "Dynamic Domain Set",
    description: "可写的本地域名规则文件，支持自动学习与 API 管理",
    icon: "List",
    configSchema: [
      {
        key: "path",
        description: "指定该动态 provider 管理的本地规则文件路径。",
        label: "规则文件",
        type: "text",
        required: true,
        example: "/etc/oxidns/learned-allow.txt",
      },
      stringArrayField(
        "bootstrap_rules",
        "初始规则",
        "full:login.example.com\ndomain:example.com",
        false,
        "仅当规则文件不存在时写入初始规则。",
      ),
      {
        key: "queue_size",
        description: "定义自动学习写入队列大小。",
        label: "队列大小",
        type: "number",
        default: 1024,
        advanced: true,
      },
      {
        key: "batch_size",
        description: "定义后台 append 的批量 flush 阈值。",
        label: "批量写入条数",
        type: "number",
        default: 256,
        advanced: true,
      },
      {
        key: "flush_interval_ms",
        description: "定义后台 append 的定时 flush 间隔。",
        label: "Flush 间隔(ms)",
        type: "number",
        default: 200,
        advanced: true,
      },
    ],
  },
  {
    kind: "geosite",
    type: "provider",
    name: "Geosite",
    description: "从 geosite.dat 提取域名规则集合",
    icon: "Globe",
    configSchema: [
      {
        key: "file",
        description: "指定 geosite.dat 文件路径。",
        label: "geosite.dat",
        type: "text",
        required: true,
        example: "/etc/oxidns/geosite.dat",
      },
      stringArrayField(
        "selectors",
        "Selector",
        "cn\ngeolocation-!cn",
        false,
        "按 code 提取部分规则，也支持 code@attribute 语法按 attribute 进一步过滤。",
      ),
    ],
  },
  {
    kind: "hosts_set",
    type: "provider",
    name: "Hosts Set",
    description: "从标准 hosts 文件加载域名规则集合",
    icon: "List",
    configSchema: [
      stringArrayField(
        "files",
        "hosts 文件",
        "/etc/oxidns/hosts.txt",
        true,
        "指定标准 hosts 格式文件路径列表。",
      ),
      {
        key: "mode",
        description: "选择主机名的匹配方式：精确匹配或包含子域名。",
        label: "匹配方式",
        type: "select",
        default: "exact",
        options: [
          { label: "精确匹配", value: "exact" },
          { label: "包含子域名", value: "suffix" },
        ],
      },
    ],
  },
  {
    kind: "adguard_rule",
    type: "provider",
    name: "AdGuard Rule",
    description: "提供 AdGuard Home DNS 规则子集",
    icon: "Shield",
    configSchema: [
      stringArrayField(
        "rules",
        "内联规则",
        "||ads.example.com^\n@@||safe.ads.example.com^",
        false,
        "提供 AdGuard Home DNS 规则子集。",
      ),
      stringArrayField(
        "files",
        "规则文件",
        "/etc/oxidns/adguard.txt",
        false,
        "从外部规则文件加载。",
      ),
    ],
  },
  {
    kind: "ip_set",
    type: "provider",
    name: "IP Set",
    description: "IP / CIDR 规则集合，可被 client_ip、resp_ip、ptr_ip 引用",
    icon: "MapPin",
    configSchema: [
      stringArrayField(
        "ips",
        "IP / CIDR",
        "192.168.0.0/16\nfd00::/8",
        false,
        "定义内联 IP 或 CIDR 规则列表。",
      ),
      stringArrayField(
        "files",
        "IP 规则文件",
        "/etc/oxidns/ips.txt",
        false,
        "指定外部 IP 规则文件路径列表。",
      ),
      stringArrayField(
        "sets",
        "下游 Provider",
        "shared_ip_set\nshared_geoip",
        false,
        "引用其它 ip_set 实例。",
        {
          type: "reference",
          label: "引用 provider",
          referenceTypes: ["provider"],
          referencePrefix: "",
          example: "shared_ip_set",
        },
      ),
    ],
  },
  {
    kind: "geoip",
    type: "provider",
    name: "GeoIP",
    description: "从 geoip.dat 提取 IP / CIDR 集合",
    icon: "Globe",
    configSchema: [
      {
        key: "file",
        description: "指定 geoip.dat 文件路径。",
        label: "geoip.dat",
        type: "text",
        required: true,
        example: "/etc/oxidns/geoip.dat",
      },
      stringArrayField(
        "selectors",
        "Selector",
        "cn",
        false,
        "按 code 提取 IP / CIDR 集合。",
      ),
    ],
  },
];
