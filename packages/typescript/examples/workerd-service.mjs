// Local: wrangler dev --config examples/wrangler.jsonc --local
// Initialize inside fetch: workerd permits host entropy during a request.
import module from "@openbindings/sdk/openbindings.wasm";
import { initialize, SdkError } from "@openbindings/sdk";
import {
  prepareService,
  ValidationService,
  readBody,
  responseStatus,
} from "./service.mjs";
let service;
let cachedSchema;
export default {
  async fetch(request) {
    try {
      return await serve(request);
    } catch (error) {
      // A request suspended at an await can resume after another request
      // recovered from a trap. Its owners are then retired: retry like a trap.
      if (
        error instanceof SdkError &&
        (error.code === "wasm-trap" || error.code === "disposed-handle")
      )
        return Response.json({ code: error.code }, { status: 503 });
      throw error;
    }
  },
};

async function serve(request) {
  await initialize(module);
  if (!service || cachedSchema.disposed) {
    service?.dispose();
    service = undefined;
    const setup = prepareService(
      '{"openbindings":"0.2.0","operations":{"lookup":{"input":{"type":"integer"}}}}',
    );
    if (setup.status !== "ready") return Response.json(setup, { status: 503 });
    cachedSchema = setup.schema;
    service = new ValidationService(cachedSchema);
  }
  if (request.method === "DELETE") {
    service.dispose();
    service = undefined;
    cachedSchema = undefined;
    return new Response(null, { status: 204 });
  }
  let bytes;
  try {
    bytes = await readBody(request.body);
  } catch (error) {
    if (error instanceof RangeError)
      return Response.json({ code: "byte-limit" }, { status: 413 });
    throw error;
  }
  // DELETE can close the shared service while this request reads its body.
  if (!service)
    return Response.json({ code: "service-closed" }, { status: 503 });
  const result = await service.checkBytes(bytes);
  return Response.json(result, { status: responseStatus(result) });
}
