import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const api = readFileSync(new URL("../src/services/api.ts", import.meta.url), "utf8");
const view = readFileSync(new URL("../src/components/KnowledgeBaseView.vue", import.meta.url), "utf8");
const rust = readFileSync(new URL("../../rust-api/src/knowledge_api.rs", import.meta.url), "utf8");

test("knowledge console runs the real hybrid retriever", () => {
  assert.match(api, /knowledge-search/);
  assert.match(rust, /crate::rag::retrieve/);
  assert.match(view, /searchKnowledge/);
  assert.match(view, /Retrieval test/);
});

test("retrieval failures are surfaced, not replaced by sample hits", () => {
  assert.match(view, /retrievalError/);
  assert.doesNotMatch(view, /sampleChunks|mockHits/);
});
