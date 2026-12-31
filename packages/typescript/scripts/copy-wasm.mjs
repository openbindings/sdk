import { cp, mkdir, readFile, rm } from "node:fs/promises";
import { rustSourceIdentity, sha256 } from "./source-identity.mjs";

// A refusal sets the exit code and lets the event loop end. An error that escapes would end the
// process through the same path as process.exit(), which Node 24.17 and 26.2 can deadlock on
// while joining V8's background threads (nodejs/node#64274).
try {
  const info = JSON.parse(
    await readFile(
      new URL("../src/wasm/build-info.json", import.meta.url),
      "utf8",
    ),
  );
  if (info.rustSource.sha256 !== (await rustSourceIdentity()).sha256)
    throw new Error(
      "Generated Wasm is stale. Run npm run build:wasm before building this package.",
    );
  if (
    info.routingSha256 !==
    sha256(
      await readFile(new URL("../src/invocation/routing.ts", import.meta.url)),
    )
  )
    throw new Error(
      "Invocation routing changed. Run npm run build:wasm before building this package.",
    );
  if (
    info.budgetSha256 !==
    sha256(await readFile(new URL("../src/budget.ts", import.meta.url)))
  )
    throw new Error(
      "Admission rules changed. Run npm run build:wasm before building this package.",
    );
  if (
    info.discoverySha256 !==
    sha256(
      await readFile(new URL("../src/discovery-constants.ts", import.meta.url)),
    )
  )
    throw new Error(
      "Discovery constants changed. Run npm run build:wasm before building this package.",
    );
  for (const [name, hash] of Object.entries(info.artifacts))
    if (
      sha256(
        await readFile(new URL("../src/wasm/" + name, import.meta.url)),
      ) !== hash
    )
      throw new Error("Generated Wasm artifact changed: " + name);
  await rm(new URL("../dist/wasm/", import.meta.url), {
    recursive: true,
    force: true,
  });
  await mkdir(new URL("../dist/wasm/", import.meta.url), { recursive: true });
  await cp(
    new URL("../src/wasm/", import.meta.url),
    new URL("../dist/wasm/", import.meta.url),
    { recursive: true },
  );
  await cp(
    new URL("../src/wasm-module.d.ts", import.meta.url),
    new URL("../dist/wasm-module.d.ts", import.meta.url),
  );
  for (const name of ["LICENSE", "NOTICE"])
    await cp(
      new URL("../../../" + name, import.meta.url),
      new URL("../" + name, import.meta.url),
    );
} catch (error) {
  console.error(error);
  process.exitCode = 1;
}
