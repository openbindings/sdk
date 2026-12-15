import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {resolve, join, dirname, relative, sep} from 'node:path';
import {execFileSync, spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';

const [sdkArgument, specArgument, expected, ...options] = process.argv.slice(2);
assert.match(expected ?? '', /^[0-9a-f]{40}$/, 'An exact applied spec commit is required');
assert(options.length === 0 || (options.length === 1 && options[0] === '--self-test'), 'Only --self-test is supported after the applied spec commit');
const sdk = resolve(sdkArgument), spec = resolve(specArgument);
assert.equal(execFileSync('git', ['rev-parse', 'HEAD'], {cwd:spec, encoding:'utf8'}).trim(), expected);
assert(readFileSync(join(sdk, 'README.md'), 'utf8').includes('Applied specification revision: `' + expected + '`'), 'SDK declared spec differs from selected qualification input');
// Compatibility replay preserves the original byte stream and inventory.
// Its naming revisions are checked separately against the applied corpus.
const inventory = 'tools/qualification/inputs/blueprint/case-inventory.json';
const historical = JSON.parse(readFileSync(join(sdk, inventory), 'utf8')).spec_commit;
assert.equal(historical, '0a4a37e387b86b12966c1470b4345da2065ca414', 'Unexpected compatibility corpus revision');
const frozen = join(sdk, 'tools/qualification/inputs/spec');
let count = 0;
function compare(directory = '') {
  for (const entry of readdirSync(join(frozen, directory), {withFileTypes:true})) {
    const name = join(directory, entry.name);
    if (entry.isDirectory()) compare(name);
    else {
      assert(entry.isFile(), 'Only ordinary frozen input files are supported');
      assert(readFileSync(join(frozen, name)).equals(execFileSync('git', ['show', historical + ':' + name.split(sep).join('/')], {cwd:spec, maxBuffer:64 * 1024 * 1024})), 'Frozen spec input differs: ' + name);
      count++;
    }
  }
}
compare();
assert(count > 0, 'Frozen specification evidence is missing');

// The copy the product embeds: OBI-02 applies its derived schema and OBI-10 its meta-schemas.
const schemasPath = 'crates/openbindings-internal-schema/schemas';
const derivedPath = schemasPath + '/openbindings.schema.json';
assert(readFileSync(join(sdk, derivedPath)).equals(readFileSync(join(spec, 'openbindings.schema.json'))), 'Bundled derived schema differs from pinned spec: ' + derivedPath);
count++;

const metaSchemas = [
  'draft2020-12/schema.json',
  'draft2020-12/meta/core.json',
  'draft2020-12/meta/applicator.json',
  'draft2020-12/meta/unevaluated.json',
  'draft2020-12/meta/validation.json',
  'draft2020-12/meta/meta-data.json',
  'draft2020-12/meta/format-annotation.json',
  'draft2020-12/meta/content.json',
];
const digestsPath = schemasPath + '/DIGESTS.json';
const digests = JSON.parse(readFileSync(join(sdk, digestsPath), 'utf8'));
assert.deepEqual(Object.keys(digests).sort(), [...metaSchemas].sort(), 'Bundled meta-schema digest inventory must contain the dialect and seven vocabulary meta-schemas');
for (const name of metaSchemas) {
  assert.match(digests[name], /^[0-9a-f]{64}$/, 'Invalid SHA-256 digest: ' + name);
  const digest = createHash('sha256').update(readFileSync(join(sdk, schemasPath, name))).digest('hex');
  assert.equal(digest, digests[name], 'Bundled meta-schema SHA-256 differs: ' + schemasPath + '/' + name);
}

const externalMetaSchemas = [
  'draft2020-12/meta/format-assertion.json',
  'draft7.json',
  'draft2019-09/schema.json',
  'draft2019-09/meta/core.json',
  'draft2019-09/meta/applicator.json',
  'draft2019-09/meta/validation.json',
  'draft2019-09/meta/meta-data.json',
  'draft2019-09/meta/format.json',
  'draft2019-09/meta/content.json',
];
const externalDigestsPath = schemasPath + '/EXTERNAL-DIGESTS.json';
const externalDigests = JSON.parse(readFileSync(join(sdk, externalDigestsPath), 'utf8'));
const externalSources = JSON.parse(readFileSync(join(sdk, schemasPath, 'EXTERNAL-SOURCES.json'), 'utf8'));
assert.deepEqual(Object.keys(externalDigests).sort(), [...externalMetaSchemas].sort(), 'External meta-schema digest inventory must contain all supported standard artifacts');
assert.deepEqual(Object.keys(externalSources).sort(), [...externalMetaSchemas].sort(), 'External meta-schema source inventory must match the digest inventory');
for (const name of externalMetaSchemas) {
  assert.match(externalDigests[name], /^[0-9a-f]{64}$/, 'Invalid external SHA-256 digest: ' + name);
  assert.equal(externalSources[name].sha256, externalDigests[name], 'External source digest mismatch: ' + name);
  assert.match(externalSources[name].revision, /^[0-9a-f]{40}$/, 'External source must use an immutable revision: ' + name);
  const revision = name === 'draft7.json' ? '20a3fee852db88519dcb3bb329b7a872ebad8953'
    : name.startsWith('draft2020-12/') ? 'add836e705c9a07434c467b6b90946ba45258a73' : 'c8eb3d320f60eca7cfb18da25337a426ceb40eaa';
  const path = name === 'draft7.json' ? 'schema.json' : name.slice(name.indexOf('/') + 1);
  assert.equal(externalSources[name].url, `https://raw.githubusercontent.com/json-schema-org/json-schema-spec/${revision}/${path}`, 'External source publication changed: ' + name);
  assert.equal(externalSources[name].revision, revision, 'External source revision changed: ' + name);
  const digest = createHash('sha256').update(readFileSync(join(sdk, schemasPath, name))).digest('hex');
  assert.equal(digest, externalDigests[name], 'Bundled meta-schema SHA-256 differs: ' + schemasPath + '/' + name);
}
const allMetaSchemas = [...metaSchemas, ...externalMetaSchemas];

// Supplemental authorities justify identity certificates only. They are not
// embedded evaluation meta-schemas or replacements for the pinned OBI inputs.
const identityAuthorityPath = 'tools/qualification/inputs/identity-authority';
const identityManifest = JSON.parse(readFileSync(join(sdk, identityAuthorityPath, 'manifest.json'), 'utf8'));
const identityAuthorities = [
  'draft06/jsonschema-core.xml', 'draft06/jsonschema-validation.xml', 'draft06/schema.json',
  'v1/specs/jsonschema-core.md', 'v1/specs/jsonschema-validation.md', 'v1/specs/meta/meta.schema.json', 'v1/PROCESS.md',
];
assert.deepEqual(identityManifest.sources.map(s => s.family + '/' + s.path).sort(), [...identityAuthorities].sort(), 'Identity authority inventory must contain all seven pinned sources');
for (const source of identityManifest.sources) {
  const name = source.family + '/' + source.path;
  const revision = source.family === 'draft06' ? '59ed5f6fc6f6386e23ca51d7f31d7fe9cf696713' : '8595c839899a81abf0cb09e8cc9774b9a0a23db7';
  assert.equal(source.revision, revision, 'Identity authority revision changed: ' + name);
  assert.equal(source.url, `https://raw.githubusercontent.com/json-schema-org/json-schema-spec/${revision}/${source.path}`, 'Identity authority publication changed: ' + name);
  const bytes = readFileSync(join(sdk, identityAuthorityPath, name));
  assert.equal(bytes.length, source.bytes, 'Identity authority byte count differs: ' + name);
  assert.equal(createHash('sha256').update(bytes).digest('hex'), source.sha256, 'Identity authority SHA-256 differs: ' + name);
}

// A pin only guarantees the bytes the product uses when it names them: every
// bundled schema a crate source embeds is pinned above, and each pinned file is embedded.
const pinned = [derivedPath, ...allMetaSchemas.map(name => schemasPath + '/' + name)];
function embeddedSchemas(directory, found = new Set()) {
  for (const entry of readdirSync(directory, {withFileTypes:true})) {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) embeddedSchemas(path, found);
    else if (entry.name.endsWith('.rs')) {
      for (const [, target] of readFileSync(path, 'utf8').matchAll(/include_(?:str|bytes)!\(\s*"([^"]+\.json)"\s*\)/g)) {
        const file = relative(sdk, resolve(dirname(path), target)).split(sep).join('/');
        if (file.split('/').includes('schemas')) found.add(file);
      }
    }
  }
  return found;
}
const embedded = new Set();
for (const crate of readdirSync(join(sdk, 'crates'), {withFileTypes:true})) {
  const sources = join(sdk, 'crates', crate.name, 'src');
  if (crate.isDirectory() && existsSync(sources)) embeddedSchemas(sources, embedded);
}
for (const file of embedded) assert(pinned.includes(file), 'Embedded schema is not pinned: ' + file);
for (const file of pinned) assert(embedded.has(file), 'Pinned schema is not embedded: ' + file);

function testDrift() {
  // the unmodified copy passes; a one-byte change in each bundled input fails,
  // and so does embedding a schema outside the pin or leaving a pinned one unused.
  const temporary = mkdtempSync(join(tmpdir(), 'openbindings-spec-pinning-'));
  const embedder = 'crates/openbindings-internal-schema/src';
  try {
    const copy = join(temporary, 'sdk');
    for (const name of ['README.md', inventory, 'tools/qualification/inputs/spec', identityAuthorityPath, schemasPath, embedder]) {
      mkdirSync(dirname(join(copy, name)), {recursive:true});
      cpSync(join(sdk, name), join(copy, name), {recursive:true});
    }
    function run() {
      const result = spawnSync(process.execPath, [fileURLToPath(import.meta.url), copy, spec, expected], {encoding:'utf8'});
      assert.ifError(result.error);
      return result;
    }
    const baseline = run();
    assert.equal(baseline.status, 0, 'unmodified temporary inputs must pass: ' + baseline.stderr);
    const inputs = [
      ['tools/qualification/inputs/spec/conformance/manifest.json', 'Frozen spec input differs: ' + join('conformance', 'manifest.json')],
      [derivedPath, 'Bundled derived schema differs from pinned spec: ' + derivedPath],
      ...allMetaSchemas.map(name => [schemasPath + '/' + name, 'Bundled meta-schema SHA-256 differs: ' + schemasPath + '/' + name]),
      ...identityAuthorities.map(name => [identityAuthorityPath + '/' + name, 'Identity authority SHA-256 differs: ' + name]),
    ];
    for (const [name, message] of inputs) {
      const path = join(copy, name);
      const original = readFileSync(path);
      const altered = Buffer.from(original);
      // Preserve the JSON value to prove that verification pins exact bytes.
      const newline = original.indexOf('\n');
      assert(newline >= 0, 'test input must contain a newline: ' + name);
      altered[newline] = 0x20;
      writeFileSync(path, altered);
      const result = run();
      writeFileSync(path, original);
      assert.equal(result.status, 1, 'altered input must fail: ' + name);
      assert(result.stderr.includes(message), 'failure must identify the altered input: ' + result.stderr);
    }
    // a crate embedding another copy fails, as does a pinned file no source embeds.
    const unpinned = 'crates/openbindings/src/copy.rs';
    mkdirSync(dirname(join(copy, unpinned)), {recursive:true});
    writeFileSync(join(copy, unpinned), 'const SCHEMA: &str = include_str!("../schemas/openbindings.schema.json");\n');
    const outside = run();
    rmSync(join(copy, 'crates/openbindings'), {recursive:true});
    assert.equal(outside.status, 1, 'an embedded copy outside the pin must fail');
    assert(outside.stderr.includes('Embedded schema is not pinned: crates/openbindings/schemas/openbindings.schema.json'), 'failure must identify the unpinned copy: ' + outside.stderr);
    const source = join(copy, embedder, 'fixed_schema.rs');
    const embedding = readFileSync(source, 'utf8');
    const last = schemasPath + '/' + metaSchemas.at(-1);
    const include = 'include_str!("../schemas/' + metaSchemas.at(-1) + '")';
    assert(embedding.includes(include), 'test input must embed ' + last);
    writeFileSync(source, embedding.replace(include, '""'));
    const unused = run();
    writeFileSync(source, embedding);
    assert.equal(unused.status, 1, 'a pinned schema no source embeds must fail');
    assert(unused.stderr.includes('Pinned schema is not embedded: ' + last), 'failure must identify the unused pin: ' + unused.stderr);
    // deleting a digest must fail rather than silently stop checking that input.
    const path = join(copy, digestsPath);
    const incomplete = {...digests};
    delete incomplete[metaSchemas[0]];
    writeFileSync(path, JSON.stringify(incomplete));
    const result = run();
    assert.equal(result.status, 1, 'incomplete digest inventory must fail');
    assert(result.stderr.includes('Bundled meta-schema digest inventory'), 'failure must identify the incomplete digest inventory: ' + result.stderr);
    writeFileSync(path, JSON.stringify(digests));
    const externalPath = join(copy, externalDigestsPath);
    const missingExternal = {...externalDigests};
    delete missingExternal[externalMetaSchemas[0]];
    writeFileSync(externalPath, JSON.stringify(missingExternal));
    const externalResult = run();
    assert.equal(externalResult.status, 1, 'incomplete external digest inventory must fail');
    assert(externalResult.stderr.includes('External meta-schema digest inventory'), 'external inventory failure must be identified');
    writeFileSync(externalPath, JSON.stringify(externalDigests));
    const identityPath = join(copy, identityAuthorityPath, 'manifest.json');
    writeFileSync(identityPath, JSON.stringify({...identityManifest, sources: identityManifest.sources.slice(1)}));
    const missingIdentity = run();
    assert.equal(missingIdentity.status, 1, 'incomplete identity authority inventory must fail');
    assert(missingIdentity.stderr.includes('Identity authority inventory'), 'identity inventory failure must be identified');
    writeFileSync(identityPath, JSON.stringify({...identityManifest, sources: identityManifest.sources.map((s, i) => i ? s : {...s, revision:'0'.repeat(40)})}));
    const changedIdentity = run();
    assert.equal(changedIdentity.status, 1, 'changed identity authority revision must fail');
    assert(changedIdentity.stderr.includes('Identity authority revision changed'), 'identity revision failure must be identified');
    return inputs.length + 6;
  } finally {
    rmSync(temporary, {recursive:true, force:true});
  }
}

const regression = options.length ? {driftRegressionTests:testDrift()} : {};
console.log(JSON.stringify({appliedSpecification:expected, compatibilityRevision:historical, identicalFiles:count, verifiedMetaSchemas:metaSchemas.length, verifiedExternalMetaSchemas:externalMetaSchemas.length, verifiedIdentityAuthorities:identityAuthorities.length, ...regression}));
