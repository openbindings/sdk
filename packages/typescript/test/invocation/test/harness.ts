/** A dependency-free test registry usable in Node, browsers and Workers. */

export interface TestResult {
  readonly name: string;
  readonly ok: boolean;
  readonly message?: string;
  readonly ms: number;
}

const tests: { name: string; fn: () => Promise<void> | void }[] = [];

export function test(name: string, fn: () => Promise<void> | void): void {
  tests.push({ name, fn });
}

export class AssertionError extends Error {
  override name = "AssertionError";
}

export function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new AssertionError(message);
}

/** Structural equality through JSON text; enough for strings, numbers and arrays of them. */
export function equal(
  actual: unknown,
  expected: unknown,
  message: string,
): void {
  const a = JSON.stringify(actual);
  const e = JSON.stringify(expected);
  if (a !== e)
    throw new AssertionError(`${message}\n  actual:   ${a}\n  expected: ${e}`);
}

export async function rejects(
  promise: Promise<unknown>,
  message: string,
): Promise<unknown> {
  try {
    await promise;
  } catch (error) {
    return error;
  }
  throw new AssertionError(message);
}

/** One macrotask turn. */
export const tick = (): Promise<void> =>
  new Promise((resolve) => setTimeout(resolve, 0));

export async function ticks(n: number): Promise<void> {
  for (let i = 0; i < n; i++) await tick();
}

export async function run(
  filter?: string,
  timeoutMs = 5000,
): Promise<TestResult[]> {
  const results: TestResult[] = [];
  for (const { name, fn } of tests) {
    if (filter !== undefined && !name.includes(filter)) continue;
    const started = Date.now();
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      await Promise.race([
        Promise.resolve().then(fn),
        new Promise<never>((_, reject) => {
          timer = setTimeout(
            () => reject(new AssertionError(`timed out after ${timeoutMs} ms`)),
            timeoutMs,
          );
        }),
      ]);
      results.push({ name, ok: true, ms: Date.now() - started });
    } catch (error) {
      const message =
        error instanceof Error
          ? `${error.name}: ${error.message}`
          : String(error);
      results.push({ name, ok: false, message, ms: Date.now() - started });
    } finally {
      clearTimeout(timer);
    }
  }
  return results;
}

export function report(results: readonly TestResult[]): string {
  const lines = results.map(
    (r) =>
      `${r.ok ? "ok  " : "FAIL"} ${r.name}${r.ok ? "" : `\n     ${r.message ?? ""}`}`,
  );
  const failed = results.filter((r) => !r.ok).length;
  lines.push(`\n${results.length - failed} passed, ${failed} failed`);
  return lines.join("\n");
}
