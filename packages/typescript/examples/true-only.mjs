// An evaluator module loaded in the application's dedicated worker.
export async function prepare(root) {
  if ((await root.value()) === "true")
    return { evaluate: () => ({ status: "satisfies" }) };
  return {
    kind: "unsupported-capability",
    details: { capability: "true-only" },
    origin: root.origin,
  };
}
