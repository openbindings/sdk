// The Worker entry. wasm-bindgen's `web` output, built into `pkg/` as the
// README shows, is instantiated once per isolate from the module the runtime
// compiled at upload. The service is prepared on the first request: preparing
// draws the engine's hash seed from host entropy, which a Worker supplies only
// while it handles a request.
import module from "./pkg/rust_worker_bg.wasm";
import { initSync, Service } from "./pkg/rust_worker.js";

initSync({ module });
let service;

export default {
  async fetch(request) {
    if (request.method !== "POST")
      return new Response(null, { status: 405, headers: { allow: "POST" } });
    service ??= new Service();
    const reply = service.check(new Uint8Array(await request.arrayBuffer()));
    try {
      return new Response(reply.body, {
        status: reply.status,
        headers: { "content-type": "application/json" },
      });
    } finally {
      reply.free();
    }
  },
};
