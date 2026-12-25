/*
 * SPDX-FileCopyrightText: 2026 Sven Shi
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  fetchQueryRecordDetail,
  type QueryRecordDetail,
  type QueryRecordRow,
} from "@/lib/oxidns-api";
import {
  parseStreamRecord,
  resolveQueryRecordDetail,
} from "./query-recorder-detail";

vi.mock("@/lib/oxidns-api", () => ({
  fetchQueryRecordDetail: vi.fn(),
}));

const row: QueryRecordRow = {
  id: 1,
  created_at_ms: 1000,
  elapsed_ms: 5,
  request_id: 123,
  client_ip: "192.0.2.1",
  questions_json: [],
  has_response: true,
  answer_count: 0,
  authority_count: 0,
  additional_count: 0,
  answers_json: [],
  authorities_json: [],
  additionals_json: [],
  signature_json: [],
};

const detail: QueryRecordDetail = {
  ...row,
  steps: [
    {
      event_index: 0,
      sequence_tag: "main",
      kind: "matcher",
      tag: "test_matcher",
      outcome: "matched",
    },
  ],
};

describe("query record detail", () => {
  const fetchDetail = vi.mocked(fetchQueryRecordDetail);

  beforeEach(() => {
    fetchDetail.mockReset();
  });

  it("opens a streamed record even when the backend has evicted it", async () => {
    fetchDetail.mockRejectedValue(new Error("record not found"));
    const streamed = parseStreamRecord(JSON.stringify(detail));
    expect(streamed).toEqual(detail);

    await expect(resolveQueryRecordDetail("rec", streamed!)).resolves.toEqual(
      detail,
    );
    expect(fetchDetail).not.toHaveBeenCalled();
  });

  it("loads details for historical rows without stream steps", async () => {
    fetchDetail.mockResolvedValue({ ok: true, record: detail });

    await expect(resolveQueryRecordDetail("rec", row)).resolves.toEqual(detail);
    expect(fetchDetail).toHaveBeenCalledWith("rec", row.id);
  });
});
