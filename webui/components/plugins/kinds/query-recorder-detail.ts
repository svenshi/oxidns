/*
 * SPDX-FileCopyrightText: 2026 Sven Shi
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

import {
  fetchQueryRecordDetail,
  type QueryRecordDetail,
  type QueryRecordRow,
} from "@/lib/oxidns-api";

function isQueryRecordDetail(value: unknown): value is QueryRecordDetail {
  if (!value || typeof value !== "object") return false;
  const record = value as Partial<QueryRecordDetail>;
  return (
    typeof record.id === "number" &&
    typeof record.created_at_ms === "number" &&
    typeof record.client_ip === "string" &&
    Array.isArray(record.questions_json) &&
    Array.isArray(record.steps)
  );
}

export function parseStreamRecord(data: string): QueryRecordDetail | null {
  try {
    const parsed = JSON.parse(data) as unknown;
    return isQueryRecordDetail(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

export async function resolveQueryRecordDetail(
  tag: string,
  record: QueryRecordRow,
): Promise<QueryRecordDetail> {
  // Live records already include their complete detail and can outlive the server tail.
  if (isQueryRecordDetail(record)) return record;
  return (await fetchQueryRecordDetail(tag, record.id)).record;
}
