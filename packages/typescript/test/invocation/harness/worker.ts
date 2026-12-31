/**
 * Cloudflare Workers / workerd module entry. Tests run inside the request, as
 * timers and entropy are request-scoped there. `GET /?filter=text` selects tests.
 * The suite uses the built SDK and receives the bundled core Wasm module.
 * Not yet exercised under workerd: see ../README.md "Portability gaps".
 */
import module from "@openbindings/sdk/core.wasm";
import { report, run } from "../test/suite.ts";

export default {
  async fetch(request: Request): Promise<Response> {
    const filter = new URL(request.url).searchParams.get("filter") ?? undefined;
    const results = await run(filter, module);
    const failed = results.some((r) => !r.ok);
    const body = new URL(request.url).searchParams.has("text")
      ? report(results)
      : JSON.stringify(results, null, 2);
    return new Response(body, {
      status: failed ? 500 : 200,
      headers: {
        "content-type": body.startsWith("[")
          ? "application/json"
          : "text/plain; charset=utf-8",
      },
    });
  },
};
