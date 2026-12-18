/** Synthetic test data shared by the in-process kind and the independent delegate fixture. */

/** A synthetic kind: each binding's data string names one behaviour. */
export const KIND = "example.modes@1";

export const MODES = [
  "empty",
  "null",
  "echo",
  "count",
  "server",
  "duplex",
  "early-close",
  "output-error",
  "refused",
  "refused-null",
  "refused-reason",
  "challenge",
  "output-challenge",
  "first-only",
  "park",
  "throw",
  "flood",
  "big-error",
  "reserved",
  "preflight-context-error",
] as const;
export type Mode = (typeof MODES)[number];

export const CHALLENGE_TEXT =
  '{"message":"The fixture needs an access token.","schema":{"type":"object","properties":' +
  '{"accessToken":{"type":"string","writeOnly":true}},"required":["accessToken"]}}';

/** The only context value the challenge mode accepts. Synthetic, not a credential. */
export const GRANTED_CONTEXT = '{"accessToken":"granted"}';

function documentText(): string {
  const operations: Record<string, unknown> = {};
  const bindings: Record<string, unknown> = {};
  for (const mode of MODES) {
    operations[mode] = mode === "echo" ? { aliases: ["repeat"] } : {};
    bindings[`${mode}.b`] = { operation: mode, source: "modes", data: mode };
  }
  operations["pair"] = {};
  bindings["pair.a"] = { operation: "pair", source: "modes", data: "null" };
  bindings["pair.b"] = { operation: "pair", source: "modes", data: "null" };
  operations["foreign"] = {};
  bindings["foreign.b"] = {
    operation: "foreign",
    source: "other",
    data: "null",
  };
  return JSON.stringify({
    openbindings: "0.2.0",
    name: "Synthetic modes",
    operations,
    sources: { modes: { kind: KIND }, other: { kind: "example.other@1" } },
    bindings,
  });
}

export const DOCUMENT_TEXT = documentText();
