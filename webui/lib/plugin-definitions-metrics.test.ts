/*
 * SPDX-FileCopyrightText: 2026 Sven Shi
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

import { expect, it } from "vitest";

import { pluginKindDefinitions } from "@/lib/plugin-definitions";

it("keeps bogus-answer filtering metrics on Forward, not DHCP DNS Servers", () => {
  const forward = pluginKindDefinitions.find(({ kind }) => kind === "forward");
  const dhcp = pluginKindDefinitions.find(
    ({ kind }) => kind === "dhcp_dns_servers",
  );

  for (const metric of [
    "forward_bogus_answer_total",
    "forward_upstream_bogus_total",
  ]) {
    expect(forward?.metrics?.metricLabels).toHaveProperty(metric);
    expect(forward?.metrics?.metricHelp).toHaveProperty(metric);
    expect(dhcp?.metrics?.metricLabels).not.toHaveProperty(metric);
    expect(dhcp?.metrics?.metricHelp).not.toHaveProperty(metric);
  }
  expect(dhcp?.metrics?.metricLabels).toHaveProperty("forward_query_total");
  expect(dhcp?.configSchema?.map(({ key }) => key)).toContain(
    "gateway_fallback",
  );
});
