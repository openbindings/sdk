import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import {
  browserBootstrapSnippet,
  discoverySnippet,
  evaluatorSnippet,
  firstUseJavaScriptSnippet,
  firstUseSnippet,
} from "../scripts/readme-snippet.mjs";

const original = readFileSync(new URL("../README.md", import.meta.url), "utf8");
// Normalize the mutation fixture, never the code compiled by test:package.
const readme = original.replaceAll("\r\n", "\n");
const source = firstUseSnippet(readme);

test("README source is captured verbatim with LF or CRLF", () => {
  assert(original.includes(firstUseSnippet(original)));
  assert(source.startsWith("import { Document, type JsonInput }"));
  assert(
    source.endsWith(
      'console.log(JSON.stringify(checkInput("seven"), null, 2));\n',
    ),
  );
  assert.equal(
    firstUseSnippet(readme.replaceAll("\n", "\r\n")),
    source.replaceAll("\n", "\r\n"),
  );
});

test("README guard rejects missing, duplicate, and unclosed example fences", () => {
  for (const changed of [
    readme.replace("```ts\n", ""),
    readme.replace(
      "## Browser resource management",
      "```ts\nconst extra = true;\n```\n\n## Browser resource management",
    ),
    readme.replace(
      "## Browser resource management",
      "```ts\nconst unclosed = true;\n\n## Browser resource management",
    ),
    readme.replace(
      'console.log(JSON.stringify(checkInput("seven"), null, 2));\n```',
      'console.log(JSON.stringify(checkInput("seven"), null, 2));',
    ),
  ])
    assert.throws(() => firstUseSnippet(changed));
});

test("JavaScript, evaluator and discovery examples remain verbatim executable README blocks", () => {
  for (const extract of [
    firstUseJavaScriptSnippet,
    evaluatorSnippet,
    discoverySnippet,
  ]) {
    const snippet = extract(original);
    assert(original.includes(snippet));
    assert(snippet.includes("await initialize();"));
    assert.throws(() =>
      extract(original.replace(snippet, snippet + "```\n```")),
    );
    assert.equal(
      extract(readme.replaceAll("\n", "\r\n")),
      extract(readme).replaceAll("\n", "\r\n"),
    );
  }
});

test("the evaluator example prepares a schema that it reads itself", () => {
  assert.match(evaluatorSnippet(original), /\bschema = proof\.inputSchema\(/);
});

test("browser bootstrap remains a single verbatim executable README block", () => {
  const bootstrap = browserBootstrapSnippet(original);
  assert(original.includes(bootstrap));
  assert(bootstrap.endsWith('await import("./app.js");\n'));
  assert.throws(() =>
    browserBootstrapSnippet(
      readme.replace(
        "## Initialization",
        "```js\nawait import('./other.js');\n```\n\n## Initialization",
      ),
    ),
  );
});

test("README guard rejects an example swallowed by the preceding shell fence", () => {
  // Whatever that block holds: its closing fence is the last one before the example.
  const example = readme.indexOf("```ts\n");
  const fence = readme.lastIndexOf("\n```\n", example);
  assert(fence > 0 && example > fence);
  const changed = readme.slice(0, fence) + readme.slice(fence + "\n```".length);
  assert.notEqual(changed, readme);
  assert.throws(() => firstUseSnippet(changed));
});

test("fence length, delimiter and info strings follow top-level Markdown rules", () => {
  const markdown =
    "## First useful result\r\n\r\n~~~~ts\r\nconst x = 1;\r\n```\r\n~~~\r\n~~~~~\r\n## Initialization\r\n";
  assert.equal(firstUseSnippet(markdown), "const x = 1;\r\n```\r\n~~~\r\n");
  assert.throws(
    () => firstUseSnippet(markdown.replace("~~~~~\r\n", "~~~~~invalid\r\n")),
    /unclosed/,
  );
  assert.throws(() =>
    firstUseSnippet("## First useful result\n```ts`invalid\nx\n```\n"),
  );
});
