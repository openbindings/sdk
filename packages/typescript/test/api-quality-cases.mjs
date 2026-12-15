import { defaultEvaluator } from "../dist/json-schema-evaluator.js";
import * as testing from "../dist/testing.js";
import { prepareInput } from "./conformant-contracts.mjs";
/** Public-API checks shared by repository and freshly installed host consumers. */
export async function apiQualityCases(sdk, http) {
  let assertions = 0;
  const check = (value, message) => {
    assertions++;
    if (!value) throw new Error(message);
  };
  const owners = [];
  const own = (value) => {
    owners.push(value);
    return value;
  };
  const parsed = (text) => {
    const r = sdk.Document.parse(text);
    check(r.status === "parsed", "document admission");
    return own(r.value);
  };
  const exact = (text) => {
    const r = sdk.parseJson(text);
    check(r.status === "parsed", "exact admission");
    return own(r.value);
  };
  const ready = (proof, name, options) => {
    const r = prepareInput(proof, name, options);
    check(r.status === "ready", "ready " + name);
    return own(r.schema);
  };
  const throws = (fn, predicate, label) => {
    let error;
    try {
      fn();
    } catch (e) {
      error = e;
    }
    check(error && predicate(error), label);
  };
  // Warm instance-lifetime meta-schema state before checking live storage deltas.
  const warm = sdk.Document.parse(
    '{"openbindings":"0.2.0","operations":{"run":{"input":{"type":"integer"}}}}',
  );
  warm.value.validate().document?.dispose();
  const warmPrepared = prepareInput(warm.value, "run");
  if (warmPrepared.status !== "ready")
    throw new Error("Warmup did not prepare.");
  warmPrepared.schema.evaluate(1);
  warmPrepared.schema.dispose();
  warm.value.dispose();
  const baseline = testing.liveStorageOwners();
  try {
    // OBI-01's five new cases plus CONFORMANCE-06, also run after npm packing.
    for (const [token, member, conforms] of [
      [String.raw`"\ud800"`, false, false],
      [String.raw`"\udc00"`, true, false],
      [String.raw`"\ude00\ud83d"`, false, false],
      [String.raw`"\ud83d\ude00"`, false, true],
      [String.raw`"\uffff"`, false, true],
      [String.raw`"\ud800"`, false, false],
    ]) {
      const text = member
        ? `{"openbindings":"0.2.0","operations":{"op":{"input":{"type":"object","properties":{${token}:{}}}}}}`
        : `{"openbindings":"0.2.0","description":${token},"operations":{}}`;
      const document = parsed(text);
      const checked = document.validate();
      check(
        (checked.status === "conformant") === conforms,
        "surrogate proof boundary",
      );
      check(
        new TextDecoder().decode(document.toBytes()) === text,
        "exact draft bytes",
      );
      for (const validation of [checked, sdk.validateDocument(text)]) {
        check(validation.status !== "version-refused", "supported version");
        if (validation.status === "conformant") own(validation.document);
        const report = validation.report;
        check(
          report.conclusion === (conforms ? "conformant" : "non-conformant"),
          "surrogate conclusion",
        );
        check(
          report.findings.length === (conforms ? 0 : 1),
          "surrogate findings count",
        );
        for (const [rule, evidence] of Object.entries(report.evidence))
          check(
            evidence ===
              (conforms
                ? "met"
                : rule === "OBI-01"
                  ? "violated"
                  : "not-applicable"),
            "rule prerequisites",
          );
        if (!conforms) {
          const finding = report.findings[0];
          check(
            finding.rule === "OBI-01" && finding.code === "unpaired-surrogate",
            "surrogate rule and code",
          );
          // A member name's unpaired unit is kept exactly, as JavaScript can.
          check(
            finding.location.pointer ===
              (member
                ? "/operations/op/input/properties/\udc00"
                : "/description"),
            "surrogate pointer",
          );
          check(
            finding.location.byteOffset === text.indexOf(token),
            "surrogate token offset",
          );
          check(
            finding.location.line === 1 &&
              finding.location.byteColumn === text.indexOf(token) + 1,
            "surrogate line and column",
          );
        }
      }
    }
    check(
      !("discover" in sdk) && !("Publication" in sdk),
      "root HTTP removals",
    );
    check(
      !("fromParsed" in sdk.ConformantDocument),
      "proof constructor removal",
    );
    const document = parsed(
      '{"openbindings":"0.2.0","operations":{"run":{"aliases":["execute"],"input":{"type":"integer"}},"empty":{},"never":{"input":false},"object":{"input":{"const":{"n":9007199254740993}}},"remote":{"input":{"$ref":"https://schema.test/id"}}}}',
    );
    const inspected = own(document.validate().document);
    const operation = inspected.operationIdentifiedBy("execute");
    check(Object.isFrozen(operation), "frozen canonical selected operation");
    check(operation.aliases === operation.aliases, "stable frozen array field");
    throws(
      () => {
        operation.key = "edit";
      },
      (e) => e instanceof TypeError,
      "runtime readonly",
    );
    check(
      inspected.operationIdentifiedBy("missing") === undefined,
      "missing selection",
    );
    const ambiguous = parsed(
      '{"openbindings":"0.2.0","operations":{"z":{"aliases":["x"]},"a":{"aliases":["x"]}}}',
    );
    check(
      ambiguous.validate().report.evidence["OBI-05"] === "violated",
      "alias collision excludes proof",
    );
    const duplicate = parsed(
      '{"openbindings":"0.2.0","operations":{"a":{"aliases":["x","x"]}}}',
    );
    const repeated = duplicate.validate();
    check(repeated.status === "conformant", "same owner repeated alias");
    const repeatedProof = own(repeated.document);
    check(
      repeatedProof.operationIdentifiedBy("x").key === "a",
      "one alias owner",
    );
    for (const text of [
      '{"openbindings":"0.2.0"}',
      '{"openbindings":"0.2.0","operations":[]}',
      '{"openbindings":"0.2.0","operations":{"run":7}}',
    ]) {
      const invalid = parsed(text);
      const validation = invalid.validate();
      check(
        validation.status === "report" &&
          validation.report.conclusion === "non-conformant",
        "invalid structure excludes proof",
      );
      check(
        validation.report.findings.some((finding) =>
          Number.isInteger(finding.location?.byteOffset),
        ),
        "located conformance evidence",
      );
      const raw = own(invalid.value());
      check(raw.text === text, "raw invalid evidence preserved");
    }
    const aliases = parsed(
      '{"openbindings":"0.2.0","operations":{"run":{"aliases":7}}}',
    );
    check(
      aliases
        .validate()
        .report.findings.some(
          (finding) => finding.location?.pointer === "/operations/run/aliases",
        ),
      "malformed alias original location",
    );
    const validated = document.validate();
    check(validated.status === "conformant", "document proof");
    const conformant = own(validated.document);
    check(
      conformant.inputSchema("empty") === undefined,
      "absent contract setup",
    );
    check(
      conformant.operationIdentifiedBy("missing") === undefined,
      "missing operation setup",
    );
    check(
      ambiguous.validate().status === "report",
      "ambiguous documents cannot construct contracts",
    );
    const remote = prepareInput(conformant, "remote");
    check(
      remote.status === "ready",
      "qualified missing-resource contract prepares ready",
    );
    own(remote.schema);
    const remoteResult = remote.schema.evaluate(null);
    check(
      remoteResult.status === "no-verdict" &&
        remoteResult.detail.reason === "resource-unavailable",
      "bare missing resource remains undecidable at validation",
    );
    const cancelled = new AbortController();
    cancelled.abort();
    const runContract = own(conformant.inputSchema("run"));
    const beforeCancel = testing.liveStorageOwners();
    const cancelledSetup = runContract.prepare(defaultEvaluator, {
      signal: cancelled.signal,
    });
    check(
      cancelledSetup.status === "refused" &&
        cancelledSetup.failure.kind === "cancelled",
      "setup cancellation",
    );
    check(
      testing.liveStorageOwners() === beforeCancel,
      "no ready owner on cancellation",
    );
    const input = ready(conformant, "run");
    const never = ready(conformant, "never");
    check(never.evaluate(null).status === "fails", "false is present contract");
    const nullDoc = parsed(
      '{"openbindings":"0.2.0","operations":{"run":{"input":null}}}',
    );
    check(
      nullDoc.validate().status === "report",
      "null schema rejects the document; it is not absence",
    );
    check(input.evaluate(7).status === "satisfies", "ordinary validation");
    check(
      input.evaluate("7").status === "fails",
      "ordinary string not JSON text",
    );
    check(
      input.evaluate(NaN).error.code === "non-finite-number",
      "ordinary admission distinct",
    );
    check(
      input.evaluate({ "a/~": undefined }).error.instancePointer === "/a~1~0",
      "ordinary escaped pointer",
    );
    const getter = {
      get secret() {
        throw new Error("getter must not execute");
      },
    };
    check(
      input.evaluate(getter).error.code === "accessor-property",
      "getter not invoked",
    );
    const cycle = {};
    cycle.loop = cycle;
    check(
      input.evaluate(cycle).error.instancePointer === "/loop",
      "cycle edge pointer",
    );
    check(input.evaluate([,]).error.code === "sparse-array", "sparse refusal");
    for (const value of ["\ud800", { v: "\ud800" }, { "\ud800": 1 }])
      check(
        input.evaluate(value).status !== "input-error",
        "escaped surrogate admission preserved",
      );
    const trap = new Error("caller trap");
    const proxy = new Proxy(
      {},
      {
        getPrototypeOf() {
          throw trap;
        },
      },
    );
    check(
      input.evaluate(proxy, { signal: cancelled.signal }).detail.reason ===
        "cancelled",
      "cancel before ordinary traversal",
    );
    throws(
      () => input.evaluate(proxy),
      (e) => e === trap,
      "caller exception retained",
    );
    check(
      input.evaluate(NaN, { signal: cancelled.signal }).detail.reason ===
        "cancelled",
      "cancellation precedes admission",
    );
    throws(
      () => input.evaluate(7, { signal: { aborted: true } }),
      (e) => e.code === "invalid-work-options",
      "options validated",
    );
    const large = exact("9007199254740993");
    const object = ready(conformant, "object");
    const beforeValue = testing.liveStorageOwners();
    check(
      object.evaluate({ n: large }).status === "satisfies",
      "nested exact token",
    );
    check(large.text === "9007199254740993", "nested owner remains");
    check(
      object.evaluate({ n: 9007199254740992 }).status === "fails",
      "rounded ordinary differs",
    );
    check(
      object.evaluate({ n: large, bad: undefined }).status === "input-error",
      "partial ordinary refusal",
    );
    check(
      testing.liveStorageOwners() === beforeValue,
      "ordinary temporary cleanup",
    );
    const dead = exact("7");
    dead.dispose();
    throws(
      () => input.evaluate(dead, { signal: cancelled.signal }),
      (e) => e.code === "disposed-handle",
      "root misuse before cancellation",
    );
    throws(
      () => object.evaluate({ n: dead }),
      (e) => e.code === "disposed-handle",
      "nested misuse",
    );
    check(
      testing.liveStorageOwners() === beforeValue,
      "nested refusal cleanup",
    );
    const during = new AbortController();
    const duringProxy = new Proxy(
      { n: large },
      {
        ownKeys(target) {
          during.abort();
          return Reflect.ownKeys(target);
        },
      },
    );
    check(
      object.evaluate(duringProxy, { signal: during.signal }).detail.reason ===
        "cancelled",
      "post admission control check",
    );
    check(
      testing.liveStorageOwners() === beforeValue,
      "post admission cancellation cleanup",
    );
    // The bridge's actual pinned input-error kind is "limit" (capital L).
    // A large exact fragment is admitted by itself; embedding it can exceed the
    // aggregate parse limit even though the ordinary encoder borrows its tokens.
    const deep = exact("[".repeat(10000) + "0" + "]".repeat(10000));
    const beforeDepthRefusal = testing.liveStorageOwners();
    const depthRefusal = input.evaluate({ nested: deep });
    check(
      depthRefusal.status === "input-error",
      "real aggregate admission limit",
    );
    check(
      depthRefusal.error.code === "depth-limit" &&
        depthRefusal.error.instancePointer === null,
      "aggregate limit truthful unknown pointer",
    );
    let editing = sdk.Document.create();
    let editFailure;
    try {
      editing = replaceDocument(editing, editing.set("/x-deep", deep));
    } catch (error) {
      editFailure = error;
    } finally {
      editing.dispose();
    }
    check(
      editFailure instanceof sdk.EditError &&
        editFailure.code === "depth-limit" &&
        editFailure.inputPointer === null,
      "real encoded edit limit",
    );
    check(
      deep.text.length === 20001,
      "supplied exact owner survives aggregate limit",
    );
    check(
      testing.liveStorageOwners() === beforeDepthRefusal,
      "aggregate limit cleanup",
    );
    check(input.evaluate(8).status === "satisfies", "healthy reuse");
    const intSchema = exact('{"type":"integer"}');
    const stringSchema = exact('{"type":"string"}');
    const resources = own(
      new sdk.ExternalSchemas([["https://schema.test/id", intSchema]]),
    );
    const others = own(
      new sdk.ExternalSchemas([["https://schema.test/id", stringSchema]]),
    );
    const a = ready(conformant, "remote", { resources }),
      b = ready(conformant, "remote", { resources: others });
    check(
      a.evaluate(7).status === "satisfies" && b.evaluate(7).status === "fails",
      "same URI isolation",
    );
    const beforeBatch = testing.liveStorageOwners();
    for (const entries of [
      [
        ["https://schema.test/id", intSchema],
        ["https://schema.test/id#", intSchema],
      ],
      [
        ["https://schema.test/id", intSchema],
        ["relative", intSchema],
      ],
      [
        ["https://schema.test/id", intSchema],
        ["https://schema.test/other", dead],
      ],
    ]) {
      throws(
        () => new sdk.ExternalSchemas(entries),
        () => true,
        "batch refusal",
      );
      check(
        testing.liveStorageOwners() === beforeBatch,
        "atomic resource cleanup",
      );
      check(intSchema.text === '{"type":"integer"}', "input schema survives");
    }
    function* throwing() {
      yield ["https://schema.test/id", intSchema];
      throw trap;
    }
    throws(
      () => new sdk.ExternalSchemas(throwing()),
      (e) => e === trap,
      "iterator exception preserved",
    );
    check(testing.liveStorageOwners() === beforeBatch, "iterator cleanup");
    own(new sdk.ExternalSchemas([["https://schema.test/healthy", intSchema]]));
    const checked = document.validate();
    check(checked.status === "conformant", "proof");
    const proof = own(checked.document);
    const publication = own(new http.Publication(proof));
    proof.dispose();
    document.dispose();
    conformant.dispose();
    runContract.dispose();
    resources.dispose();
    check(operation.key === "run", "detached selected record");
    const child = own(inspected.operationValue(operation.key));
    inspected.dispose();
    check(operation.key === "run", "detached record survives proof disposal");
    check(child.text.includes("execute"), "retained exact child");
    check(a.evaluate(7).status === "satisfies", "retained ready resource");
    const held = own(input.retain());
    input.dispose();
    await Promise.resolve();
    check(held.evaluate(9).status === "satisfies", "retain across await");
    throws(
      () => input.evaluate(7, { signal: cancelled.signal }),
      (e) => e.code === "disposed-handle",
      "disposed prepared before cancellation",
    );
    const response = publication.respond(
      new Request("https://host.test/.well-known/openbindings"),
    );
    check(response.status === 200, "shared realm publication");
    check(
      (await response.text()).includes("9007199254740993"),
      "copied publication exact",
    );
    const notConformant = parsed(
      '{"openbindings":"0.2.0","operations":{},"unknown":1}',
    );
    throws(
      () => new http.Publication(notConformant),
      () => true,
      "runtime forged proof refused",
    );
    return { assertions, baseline };
  } finally {
    for (const owner of owners.reverse()) owner.dispose();
    check(
      testing.liveStorageOwners() === baseline,
      `complete owner cleanup: ${testing.liveStorageOwners()} vs ${baseline}`,
    );
  }
}

// Test fixture cursor: keep the new immutable snapshot and release its predecessor.
function replaceDocument(previous, next) {
  previous.dispose();
  return next;
}
