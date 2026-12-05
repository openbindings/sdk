// Run in a child with --expose-gc --wasm-max-mem-pages=128.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { setImmediate } from "node:timers/promises";
import * as sdk from "../dist/index.js";

const cycles = Number(process.argv[2] ?? 24);
assert.ok(Number.isSafeInteger(cycles) && cycles >= 8 && cycles % 8 === 0);
const module = await WebAssembly.compile(
  await readFile(
    new URL("../dist/wasm/openbindings_wasm_bg.wasm", import.meta.url),
  ),
);
// Valid JSON inside the SDK's admission limit. Copying it to an 8 MiB
// instance invokes the real Rust allocation-failure path.
const input = new Uint8Array(8 * 1024 * 1024).fill(0x20);
input[0] = 0x30;
const small =
  '{"openbindings":"0.2.0","operations":{"a":{"input":{"type":"integer"}}}}';
const instantiate = WebAssembly.instantiate;
let instance,
  instantiations = 0;
WebAssembly.instantiate = async (compiled, imports) => {
  if (compiled !== module) return instantiate(compiled, imports);
  const result = await instantiate(compiled, imports);
  instance = result;
  instantiations++;
  return result;
};
await sdk.initialize(module);
const validation = sdk.validateDocument(small);
assert.equal(validation.status, "conformant");
validation.document.dispose();
const firstOwner = sdk.Document.create();
// Keep one owner throughout and four more in rotation. Neither unbounded
// caller retention nor an SDK-side list of expired generations is needed.
const owners = [],
  retired = [];
async function collectRetired() {
  // A WeakRef's target is kept through the current JS job. Give V8 fresh
  // jobs for collection and finalization, even when the owner remains live.
  for (let i = 0; i < 3; i++) {
    await setImmediate();
    global.gc();
  }
  await setImmediate();
  for (const ref of retired) {
    assert.equal(
      ref.instance.deref(),
      undefined,
      "retired instance is retained",
    );
    assert.equal(ref.memory.deref(), undefined, "retired memory is retained");
    assert.equal(
      ref.buffer.deref(),
      undefined,
      "retired buffer/view is retained",
    );
  }
  retired.length = 0;
}
for (let cycle = 1; cycle <= cycles; cycle++) {
  const slot = (cycle - 1) % 4;
  owners[slot]?.dispose();
  owners[slot] = sdk.Document.parse(small).value;
  assert.throws(
    () => sdk.parseJson(input),
    (e) => e instanceof sdk.SdkError && e.code === "wasm-trap",
  );
  retired.push({
    instance: new WeakRef(instance),
    memory: new WeakRef(instance.exports.memory),
    buffer: new WeakRef(instance.exports.memory.buffer),
  });
  await sdk.initialize();
  const validation = sdk.validateDocument(small);
  assert.equal(validation.status, "conformant");
  validation.document.dispose();
  assert.equal(owners[slot].disposed, true);
  if (cycle % 8 === 0) await collectRetired();
}
assert.throws(() => firstOwner.toBytes(), { code: "disposed-handle" });
firstOwner.dispose();
for (const owner of owners) owner.dispose();
console.log(JSON.stringify({ cycles, instantiations }));
