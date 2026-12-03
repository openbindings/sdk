// The ECMAScript oracle for the evaluator's backtracking matcher: patterns
// with lookaround and backreferences, read as ECMA-262 11th edition (ES2020)
// section 21.2.2 reads them with Unicode semantics. V8 follows that edition's
// matching semantics for these constructs: a quantifier resets its atom's
// captures on each iteration and refuses an empty iteration past its minimum,
// lookaround is atomic, a lookbehind matches right to left, and a
// backreference to a group that has not matched matches the empty string.
// Each result is V8's `u`-flag matcher run as section 21.2.5.2.2
// (RegExpBuiltinExec) searches: from each code point boundary in turn, with the
// sticky flag. A plain `test` also starts between a surrogate pair's halves,
// where `\B` then holds; trying code point boundaries agrees with every
// recorded result of `pattern-ecma.json` V8 gives without that departure.
//
// Seeded generated patterns combine groups, quantifiers (greedy and lazy),
// alternation, anchors, word boundaries, lookaround and backreferences over a
// small alphabet, each with every string of up to three characters of that
// alphabet and some longer ones, multi-byte and astral characters among them.
// Fixed rows then hold the specification's own examples, the cases where a
// Perl-style engine would differ, and word boundaries beside astral
// characters. Every pattern is valid with Unicode semantics.
// `pattern_correctness.rs` checks the evaluator against the recorded results
// through `pattern` and `patternProperties`; the TypeScript suite's
// `pattern-backtracking.test.mjs` derives them again from the running V8 on
// every run.
//
// Regenerate with: node crates/openbindings-json-schema-evaluator/tests/fixtures/pattern-backtracking.mjs --write
import { readFileSync, writeFileSync } from "node:fs";

export const FIXTURE = new URL("./pattern-backtracking.json", import.meta.url);
export const SPEC = { seed: 20261202, patterns: 600 };

const ALPHABET = ["a", "b", "c"];
const LONGER = ["aaaa", "abab", "abcabc", "aabb", "baab", "cabbac", "aaaaab", "abcba", "bbbbbbbb", "abaabaab", "a😀b", "😀a😀", "éaé"];

// Mulberry32: a small seeded generator, so the rows are reproducible anywhere.
function generator(seed) {
  let state = seed >>> 0;
  const next = () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const below = (n) => Math.floor(next() * n);
  return { next, below, pick: (items) => items[below(items.length)] };
}

function strings() {
  const out = [""];
  let level = [""];
  for (let length = 1; length <= 3; length++) {
    level = level.flatMap((prefix) => ALPHABET.map((c) => prefix + c));
    out.push(...level);
  }
  return [...out, ...LONGER];
}

const QUANTIFIERS = ["*", "+", "?", "{2}", "{0,2}", "{1,}", "*?", "+?", "??", "{0,2}?", "{1,}?"];
const SETS = ["a", "b", "c", ".", "[ab]", "[^a]", String.raw`\w`];

// One generated pattern. Group numbers are fixed afterwards, so a
// backreference may name a group before or after it.
function pattern(random) {
  let groups = 0;
  let names = 0;
  let backtracking = false;
  const references = [];
  function disjunction(depth) {
    const alternatives = [alternative(depth)];
    while (random.next() < 0.2) alternatives.push(alternative(depth));
    return alternatives.join("|");
  }
  function alternative(depth) {
    const terms = [];
    const count = 1 + random.below(3);
    for (let i = 0; i < count; i++) terms.push(term(depth));
    return terms.join("");
  }
  function term(depth) {
    const roll = random.next();
    if (roll < 0.06) return random.pick(["^", "$"]);
    if (roll < 0.1) return random.pick([String.raw`\b`, String.raw`\B`]);
    if (roll < 0.24 && depth < 3) {
      backtracking = true;
      return random.pick(["(?=", "(?!", "(?<=", "(?<!"]) + disjunction(depth + 1) + ")";
    }
    if (roll < 0.34) {
      backtracking = true;
      const reference = `\u0000${references.length}\u0000`;
      references.push(random.next() < 0.3);
      return reference + (random.next() < 0.3 ? random.pick(QUANTIFIERS) : "");
    }
    let atom;
    if (roll < 0.58 && depth < 3) {
      const kind = random.below(3);
      if (kind === 0) {
        groups++;
        atom = "(" + disjunction(depth + 1) + ")";
      } else if (kind === 1) {
        groups++;
        atom = `(?<g${names++}>` + disjunction(depth + 1) + ")";
      } else {
        atom = "(?:" + disjunction(depth + 1) + ")";
      }
    } else {
      atom = random.pick(SETS);
    }
    return atom + (random.next() < 0.4 ? random.pick(QUANTIFIERS) : "");
  }
  let text = disjunction(0);
  if (!backtracking || groups === 0) return null;
  // Name each reference: by number, or by name when one exists.
  text = text.replace(/\u0000(\d+)\u0000/g, (_, index) =>
    references[index] && names > 0
      ? String.raw`\k<g${random.below(names)}>`
      : "\\" + (1 + random.below(groups)),
  );
  return text;
}

// Fixed rows: the specification's examples, and where ECMA-262 departs from
// Perl-style engines.
const FIXED = [
  // Section 21.2.2.5.1's examples, with the strings it uses.
  [String.raw`(z)((a+)?(b+)?(c))*`, ["zaacbbbcac", "zc", "z", ""]],
  [String.raw`(a*)*`, ["b", "", "aa"]],
  [String.raw`(a*)b\1+`, ["baaaac", "b", "aab"]],
  // Section 21.2.2.8.2's examples.
  [String.raw`(?=(a+))`, ["baaabac", "b"]],
  [String.raw`(?=(a+))a*b\1`, ["baaabac", "baaabc", "ab"]],
  [String.raw`(.*?)a(?!(a+)b\2c)\2(.*)`, ["baaabaac", "abc", "aabac"]],
  // A reference to a group that has not matched matches the empty string.
  [String.raw`(a)|\1b`, ["b", "a", "c"]],
  [String.raw`^\1(a)$`, ["a", "aa", ""]],
  [String.raw`^(?:(a)|b)\1$`, ["b", "aa", "ba", "bb"]],
  // Each iteration resets its atom's captures.
  [String.raw`^(?:(a)|b)*\1$`, ["aba", "ab", "abb", "ba", "aa", "bab"]],
  [String.raw`^(?:(a)|(b))+\1\2$`, ["ab", "aba", "abab", "ba", "bab"]],
  // An empty iteration past the minimum is refused.
  [String.raw`^(?:a?)*$`, ["", "a", "aa", "b"]],
  [String.raw`^(?:(?=(a))|b)*\1$`, ["", "a", "b", "ba", "ab"]],
  [String.raw`^(a|)+\1$`, ["", "a", "aa", "aaa"]],
  // Lookaround is atomic.
  [String.raw`^(?=(a+))a\1$`, ["aaa", "aa", "aaaa"]],
  [String.raw`^(?!(a)b)\1`, ["a", "ab", "b"]],
  // A lookbehind matches right to left, so its captures and references read
  // that way.
  [String.raw`(?<=(a+))b\1`, ["aab", "aaba", "aabaa", "ab"]],
  [String.raw`(?<=\1(a))b`, ["aab", "ab", "b"]],
  [String.raw`(?<=(a)\1)b`, ["aab", "ab"]],
  [String.raw`(?<=(?:a|ab)c)d`, ["acd", "abcd", "bcd"]],
  [String.raw`(?<=^a*)b`, ["aab", "cab", "b"]],
  [String.raw`(?<!a)b`, ["ab", "cb", "b"]],
  [String.raw`(?<=a{2})b`, ["aab", "ab"]],
  [String.raw`(?<=(a|b)*?c)d`, ["abcd", "cd", "ad"]],
  // Common uses.
  [String.raw`^(?=.*[A-Z])(?=.*\d).{8,}$`, ["Password1", "password1", "PASSWORD", "Pass1", "abcdefgH9"]],
  [String.raw`^(?!.*(.)\1)[a-z]+$`, ["abc", "abbc", "aba", ""]],
  [String.raw`^(["']).*\1$`, ['"a"', "'a'", "\"a'", "''"]],
  [String.raw`\b(\w+)\s+\1\b`, ["the the", "the then", "a a"]],
  [String.raw`^(?<year>\d{4})-(?<month>\d{2})-\k<month>$`, ["2026-12-12", "2026-12-02"]],
  [String.raw`(?<!\d)\d{3}(?!\d)`, ["123", "1234", "a123b"]],
  [String.raw`é(?=ß)|(?<=😀)x`, ["éß", "é", "😀x", "x"]],
  // Word boundaries beside astral characters, which are not word characters.
  [String.raw`(?=😀)\B`, ["😀", "a😀", "😀😀", " 😀"]],
  [String.raw`(?<=😀)\B`, ["😀", "😀a", "😀😀", "😀 "]],
  [String.raw`^(?:(?=.)\B.)+$`, ["😀😀", "😀a", " 😀", "😀"]],
  [String.raw`(?<=a)\b(?=😀)`, ["a😀", "😀a", "aa😀"]],
];

const units = (text) => Array.from({ length: text.length }, (_, i) => text.charCodeAt(i));

export function rows(spec = SPEC) {
  const random = generator(spec.seed);
  const out = [];
  const seen = new Set();
  const all = strings();
  while (out.length < spec.patterns) {
    const text = pattern(random);
    if (text === null || seen.has(text)) continue;
    try {
      new RegExp(text, "u");
    } catch {
      continue;
    }
    seen.add(text);
    out.push({ pattern: text, strings: all });
  }
  for (const [text, strings] of FIXED) out.push({ pattern: text, strings });
  return out;
}

// Whether a match starts at some code point boundary of `text`.
export function matches(pattern, text) {
  const regex = new RegExp(pattern, "uy");
  for (let at = 0; ; at += text.codePointAt(at) > 0xffff ? 2 : 1) {
    regex.lastIndex = at;
    if (regex.test(text)) return true;
    if (at >= text.length) return false;
  }
}

export function fixture(spec = SPEC) {
  return {
    node: process.version,
    v8: process.versions.v8,
    spec,
    rows: rows(spec).map(({ pattern, strings }) => ({
      pattern: units(pattern),
      strings: strings.map(units),
      matches: strings.map((s) => (matches(pattern, s) ? "1" : "0")).join(""),
    })),
  };
}

export function checkedIn() {
  return JSON.parse(readFileSync(FIXTURE, "utf8"));
}

if (process.argv.includes("--write")) {
  writeFileSync(FIXTURE, `${JSON.stringify(fixture())}\n`);
}
