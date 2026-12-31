// Generate the SDK's invocation decision tables from Rust.
#[path = "../crates/openbindings/src/document/constraint.rs"]
mod constraint;

#[path = "../crates/exact-json-value/src/depth.rs"]
mod depth;

#[path = "../crates/openbindings-invocation/src/operation/routing/program.rs"]
mod program;

#[path = "../crates/openbindings-invocation/src/operation/routing/identity.rs"]
mod identity;

#[path = "../crates/openbindings-invocation/src/operation/routing/kinds.rs"]
mod kinds;

#[path = "../crates/openbindings-invocation/src/channel/policy.rs"]
mod policy;

#[path = "../crates/openbindings-invocation/src/channel/terminal.rs"]
mod terminal;

#[path = "../crates/openbindings-invocation/src/roles.rs"]
mod roles;

#[path = "../crates/openbindings-context/src/admission.rs"]
mod admission;

#[path = "../crates/openbindings-invocation/src/carrier.rs"]
mod carrier;

/// Structural envelopes of operation-invoker 0.1. The binding-invoker
/// wire protocol is a different contract. Its output has no binding name.
/// Payload decoding and identity across frames are separate checks.
fn frames() {
    let input = [
        ("open", Some("input")),
        ("input", Some("value")),
        ("close", None),
    ];
    let output = [
        ("output", Some("value")),
        ("input_closed", None),
        ("complete", None),
        ("error", Some("error")),
    ];
    println!(
        "export type FrameShape = {{ readonly allowed: readonly string[]; readonly payload?: string }};"
    );
    for (name, events, common) in [
        ("inputFrames", input.as_slice(), &["kind"][..]),
        ("outputFrames", output.as_slice(), &["kind", "binding"][..]),
    ] {
        println!("export const {name} = new Map<string, FrameShape>([");
        for (kind, field) in events {
            let mut allowed = common.to_vec();
            allowed.extend(field);
            let payload = field
                .map(|key| format!(", payload: {key:?}"))
                .unwrap_or_default();
            println!("  [{kind:?}, {{ allowed: {allowed:?}{payload} }}],");
        }
        println!("]);");
    }
}

/// An operation-invoker serving adapter observes the transport separately
/// from the state of input to its provider. A half-close is not transport
/// loss. A second open is invalid even after the input side has closed.
/// For outer scanner refusals, late data is discarded without a new answer.
fn exchange() {
    let protocol = "ERR_FRAME_PROTOCOL";
    let lost = "ERR_TRANSPORT_CLOSED";
    let local = "ERR_EXECUTION_FAILED";
    println!(
        "export const frameFailure = {:?} as const;",
        [protocol, local]
    );
    // Both serving paths distinguish an unadmitted document from a host
    // failure. Once the document was admitted, refusal belongs to the host.
    println!(
        "export const openingFailure = {{ invalid: {protocol:?}, host: {local:?} }} as const;"
    );
    // OperationPreflightResult is open to extra properties. Observe the two
    // required members, retaining a literal null challenge separately.
    println!(
        "export const adviceRequired = {:?} as const;",
        ["binding", "challenge"]
    );
    println!("export const adviceReply = new Map<unknown, \"Error\" | \"Result\" | {lost:?}>([");
    for (kind, disposition) in [("lost", lost), ("error", "Error"), ("result", "Result")] {
        println!("  [{kind:?}, {disposition:?}],");
    }
    println!("]);");
    println!("export const inputDisposition = {{");
    // Before and after either side has closed input, respectively.
    for (fact, open, closed) in [
        ("ReadFailed", lost, lost),
        ("End", lost, "Stop"),
        ("OverLimit", local, "Discard"),
        ("BadText", protocol, "Discard"),
        ("BadMember", protocol, protocol),
        ("SecondOpen", protocol, protocol),
        ("ValueTooLarge", local, local),
    ] {
        println!("  {fact}: {:?},", [open, closed]);
    }
    println!("}} as const;");
    // An adapter's own stop may replace only the terminal that it caused.
    // Deliver already committed values first. Never overwrite an earlier
    // terminal or send a second one.
    let mut replacement = Vec::new();
    for own_stop in [false, true] {
        for terminal in [false, true] {
            replacement.push(own_stop && terminal);
        }
    }
    println!("const replace = {replacement:?} as const;");
    println!(
        "export function replaceTerminal(ownStop: boolean, terminal: boolean) {{return replace[2 * Number(ownStop) + Number(terminal)];}}"
    );
    // A delegate whose own lifetime ended while waiting observes its
    // settlement first. An otherwise empty read reports an unknown result.
    println!("export const replyHandoff = [");
    for withdrawn in [false, true] {
        let reads = [false, true].map(|empty| {
            if withdrawn {
                "Cancel"
            } else if empty {
                "Loss"
            } else {
                "Decode"
            }
        });
        println!("{reads:?},");
    }
    println!("] as const;");
}

fn envelopes() {
    use carrier::Address;
    println!("export const operationEnvelope = {{");
    println!("  closed: {:?},", carrier::OPEN);
    println!("}} as const;");
    println!(
        "export const errorEnvelope = {{ closed: {:?} }} as const;",
        carrier::ERROR
    );
    // Bits, high to low: operation, binding, selection. Presence is
    // independent of the supplied value (including an explicit null).
    println!("export const addressByPresence = [");
    for bits in 0..8 {
        let op = (bits & 4 != 0).then_some(());
        let key = (bits & 2 != 0).then_some(());
        let outcome = match carrier::address(op, key, bits & 1 != 0) {
            Some(Address::Operation(())) => r#""operation""#,
            Some(Address::Binding(())) => r#""binding""#,
            None => "null",
        };
        println!("  {outcome},");
    }
    println!("] as const;");
    let permitted =
        [0, 1, 2, 3].map(|bits| carrier::selection(bits & 2 != 0, bits & 1 != 0).is_none());
    println!("export const selectionAllowed = {permitted:?} as const;");
}

fn context() {
    println!(
        "export const uniqueContextMembers = {};",
        admission::UNIQUE_CONTEXT_MEMBERS
    );
    use admission::Fact::*;
    let facts = [Missing, EmptyString, Text, Object, Other];
    let admission::Closed(fields) = admission::CHALLENGE;
    println!("export const challengeEnvelope = {{ closed: {fields:?} }} as const;");
    println!("export const challengeErrors = {{");
    for message in facts {
        println!("  {message:?}: {{");
        for schema in facts {
            match admission::challenge([message, schema]) {
                Ok(()) => println!("    {schema:?}: null,"),
                Err((_, _, location)) => println!("    {schema:?}: {location:?},"),
            }
        }
        println!("  }},");
    }
    println!("}} as const;");
}

fn main() {
    println!("// Generated by tools/emit-routing.rs from the native selection program.");
    println!(
        "export const acceptsKindByObservation = {:?} as const;",
        [
            constraint::accepts(None),
            constraint::accepts(Some(false)),
            constraint::accepts(Some(true))
        ]
    );
    println!(
        "export const defaultJsonDepth = {};",
        depth::DEFAULT_MAX_DEPTH
    );
    println!("export const start: number = {};", program::START as usize);
    println!("const steps = [");
    for (action, yes, no) in program::STEPS {
        println!("  [\"{action:?}\", {}, {}],", *yes as usize, *no as usize);
    }
    println!("] as const;");
    println!("export function step(state: number) {{");
    println!("  return steps[state];");
    println!("}}");
    responses();
    membership();
    kind_checks();
    terminals();
    refusals();
    closings();
    error_codes();
    reports();
    context();
    envelopes();
    frames();
    exchange();
    bounds();
    writes();
    outputs();
}

fn bounds() {
    use policy::*;
    let value = VALUE_BYTES.map_or_else(|| "undefined".to_string(), |n| n.to_string());
    println!("export const bounds = Object.freeze({{");
    println!("  credits: {POLL_CREDITS},");
    println!("  input: {INPUT_CAPACITY},");
    println!("  output: {OUTPUT_CAPACITY},");
    println!("  valueBytes: {value},");
    println!("  errorBytes: {ERROR_BYTES},");
    println!("  minCapacity: {MIN_CAPACITY},");
    println!("  minErrorBytes: {MIN_ERROR_BYTES},");
    println!("}} as const);");
}

// Emit both the local result and whether the host has to inspect the token.
fn writes() {
    use policy::Write;
    println!("const writes = [");
    for closed in [false, true] {
        let [(probe, small), (checked, large)] = [false, true].map(|oversized| {
            let mut measured = false;
            let result = policy::write(closed, || {
                measured = true;
                oversized
            });
            let refusal = match result {
                Write::TryQueue => "undefined",
                Write::Closed => r#""closed""#,
                Write::TooLarge => r#""too-large""#,
            };
            (measured, refusal)
        });
        assert_eq!(probe, checked);
        if !probe {
            assert_eq!(small, large);
        }
        println!("  [{probe}, {small}, {large}],");
    }
    println!("] as const;");
    println!("export function writeRefusal(closed: boolean, exceeds: () => boolean) {{");
    println!("  const [measure, small, large] = writes[Number(closed)];");
    println!("  return measure && exceeds() ? large : small;");
    println!("}}");
}

fn outputs() {
    println!("const outputs = [");
    for bits in 0..8 {
        let [(probe, denied), (checked, granted)] = [false, true].map(|credit| {
            let mut asked = false;
            let result = policy::output(bits & 4 != 0, bits & 2 != 0, bits & 1 != 0, || {
                asked = true;
                credit
            });
            (asked, result)
        });
        assert_eq!(probe, checked);
        if !probe {
            assert_eq!(denied, granted);
        }
        println!("  [{probe}, \"{denied:?}\", \"{granted:?}\"],");
    }
    println!("] as const;");
    println!("export function outputAction(");
    println!("  settled: boolean,");
    println!("  invalid: boolean,");
    println!("  full: boolean,");
    println!("  credit: () => boolean,");
    println!(") {{");
    println!("  const index = 4 * Number(settled) + 2 * Number(invalid) + Number(full);");
    println!("  const [probe, denied, granted] = outputs[index];");
    println!("  return probe && credit() ? granted : denied;");
    println!("}}");
}

fn responses() {
    use identity::{SELECTION_ERRORS, response};

    println!("const exceptions = new Map([");
    for (i, code) in SELECTION_ERRORS.iter().enumerate() {
        println!("  [\"{code}\", {}],", i + 2);
    }
    println!("]);");
    println!("const responses = [");
    for error in [None, Some("host.failure")]
        .into_iter()
        .chain(SELECTION_ERRORS.map(Some))
    {
        println!("  [");
        for selected in [false, true] {
            for named in [false, true] {
                let mut probe = false;
                let allowed = response(error, selected, named, || {
                    probe = true;
                    true
                });
                let mut checked = false;
                let refused = response(error, selected, named, || {
                    checked = true;
                    false
                });
                assert_eq!(probe, checked);
                if !probe {
                    assert_eq!(allowed, refused);
                }
                println!("    [{probe}, \"{allowed:?}\", \"{refused:?}\"],");
            }
        }
        println!("  ],");
    }
    println!("] as const;");
    println!("export function responseStep(");
    println!("  code: string | undefined,");
    println!("  selected: boolean,");
    println!("  named: boolean,");
    println!(") {{");
    println!("  const group = code === undefined ? 0 : (exceptions.get(code) ?? 1);");
    println!("  return responses[group][2 * Number(selected) + Number(named)];");
    println!("}}");
}

fn membership() {
    for (code, key) in [(roles::CHOICE, "choice"), (roles::UNKNOWN, "unknown")] {
        let mut checks = Vec::new();
        assert!(identity::permits_advice(code, |fact| {
            checks.push(fact);
            true
        }));
        for &fact in &checks {
            assert!(!identity::permits_advice(code, |f| f != fact));
        }
        if checks.len() == 2 {
            println!(
                r#"const {key}Checks = ["{:?}", "{:?}"] as const;"#,
                checks[0], checks[1]
            );
        } else {
            println!("const {key}Checks = [");
            for fact in checks {
                println!(r#"  "{fact:?}","#);
            }
            println!("] as const;");
        }
    }
    println!("type Fact = (typeof choiceChecks)[number] | (typeof unknownChecks)[number];");
    println!("export function permitsAdvice(code: string, ask: (fact: Fact) => boolean) {{");
    println!(
        "  if (code === {:?}) return unknownChecks.every(ask);",
        roles::UNKNOWN
    );
    println!(
        "  return code !== {:?} || choiceChecks.every(ask);",
        roles::CHOICE
    );
    println!("}}");
    println!("export function advicePointer(code: string) {{");
    println!(
        r#"  return code === {:?} ? "/error/code" : "/error/data";"#,
        roles::UNKNOWN
    );
    println!("}}");
    use identity::MEMBERSHIP;
    println!("const membership = {{");
    for (probe, yes, no) in MEMBERSHIP {
        println!(r#"  {probe:?}: ["{yes:?}", "{no:?}"],"#);
    }
    println!("}} as const;");
    println!("type Probe = keyof typeof membership;");
    println!("export function permitsReported(ask: (probe: Probe) => boolean) {{");
    println!(
        r#"  let next = "{:?}" as Probe | "Confirm" | "Reject";"#,
        MEMBERSHIP[0].0
    );
    println!(r#"  while (next !== "Confirm" && next !== "Reject") {{"#);
    println!("    next = membership[next][ask(next) ? 0 : 1];");
    println!("  }}");
    println!(r#"  return next === "Confirm";"#);
    println!("}}");
}

fn kind_checks() {
    println!("export function supportAction(cached: boolean) {{");
    println!(
        "  return cached ? \"{:?}\" : \"{:?}\";",
        program::support(true),
        program::support(false)
    );
    println!("}}");
    println!("const scans = {{");
    for (state, fact, yes, no) in kinds::STEPS {
        println!(r#"  {state:?}: ["{fact:?}", "{yes:?}", "{no:?}"],"#);
    }
    println!(r#"}} as const;"#);
    println!(r#"type Scan = keyof typeof scans;"#);
    println!(r#"type Observation = (typeof scans)[Scan][0];"#);
    println!(r#"export function checkKinds("#);
    println!(r#"  initial: Scan,"#);
    println!(r#"  observe: (fact: Observation) => boolean,"#);
    println!(r#") {{"#);
    println!(r#"  let state: Scan | "Confirm" | "Reject" = initial;"#);
    println!(r#"  while (state !== "Confirm" && state !== "Reject") {{"#);
    println!(r#"    state = scans[state][observe(scans[state][0]) ? 1 : 2];"#);
    println!(r#"  }}"#);
    println!(r#"  return state === "Confirm";"#);
    println!(r#"}}"#);
}

fn terminals() {
    println!("const deliveries = [");
    for settled in [false, true] {
        for value in [false, true] {
            let pair = [false, true].map(|due| terminal::delivery(settled, value, due));
            println!(r#"  ["{:?}", "{:?}"],"#, pair[0], pair[1]);
        }
    }
    println!("] as const;");
    println!("export function delivery(settled: boolean, value: boolean, due: boolean) {{");
    println!("  return deliveries[2 * Number(settled) + Number(value)][Number(due)];");
    println!("}}");
    println!("const forbidden = [");
    for emitted in [false, true] {
        let codes = terminal::forbidden_challenges(emitted);
        println!("  new Set<string>({codes:?}),");
    }
    println!("] as const;");
    println!("const terminalActions = [");
    for settled in [false, true] {
        for oversized in [false, true] {
            let pair = [false, true].map(|late| match terminal::action(settled, oversized, late) {
                terminal::Action::Refuse(refusal) => format!("{refusal:?}"),
                action => format!("{action:?}"),
            });
            println!(r#"  [{:?}, {:?}],"#, pair[0], pair[1]);
        }
    }
    println!("] as const;");
    println!("export function terminalAction(");
    println!("  settled: boolean,");
    println!("  oversized: boolean,");
    println!("  emitted: boolean,");
    println!("  code: string | undefined,");
    println!(") {{");
    println!("  const late = code !== undefined && forbidden[Number(emitted)].has(code);");
    println!("  return terminalActions[2 * Number(settled) + Number(oversized)][Number(late)];");
    println!("}}");
}

/// Findings are the TypeScript BoundaryFailureKind of the same name.
fn refusals() {
    use terminal::Refusal::*;
    println!("export const refusals = {{");
    for refusal in [
        TerminalResourceLimit,
        ChallengeAfterOutput,
        OutputResourceLimit,
        ReservedProviderCode,
    ] {
        let name = format!("{refusal:?}");
        let mut finding = String::new();
        for letter in name.chars() {
            if letter.is_uppercase() && !finding.is_empty() {
                finding.push('-');
            }
            finding.extend(letter.to_lowercase());
        }
        let (path, code) = refusal.report();
        println!("  {name}: [");
        println!("    {finding:?},");
        println!("    {path:?},");
        println!("    {code:?},");
        println!("  ],");
    }
    println!("}} as const;");
}

fn closings() {
    use terminal::Closer::*;
    println!("const closings = {{");
    for by in [Caller, Provider, Settlement] {
        println!("  {by:?}: [");
        for closed in [false, true] {
            let terminal::Closing { discard, notice } = terminal::close(by, closed);
            println!("    {{ discard: {discard}, notice: {notice} }},");
        }
        println!("  ],");
    }
    println!("}} as const;");
    println!("export type Closer = keyof typeof closings;");
    println!("export function closing(by: Closer, closed: boolean) {{");
    println!("  return closings[by][Number(closed)];");
    println!("}}");
}

fn error_codes() {
    println!("export function errorRule(code: string) {{");
    println!("  switch (code) {{");
    for &(code, _) in carrier::ERROR_RULES {
        let rule = carrier::error_rule(code);
        println!("    case {code:?}:");
        println!("      return \"{rule:?}\";");
    }
    println!("    default:");
    println!("      return \"{:?}\";", carrier::OTHER_ERROR);
    println!("  }}");
    println!("}}");
    println!("const diagnosticCodes = new Set([");
    for code in carrier::DIAGNOSTIC_CODES {
        println!("  {code:?},");
    }
    println!("]);");
    println!("export function diagnosticCode(code: string) {{");
    println!("  return diagnosticCodes.has(code) ? code : \"<redacted>\";");
    println!("}}");
}

fn optional_code(code: Option<&str>) -> String {
    code.map_or_else(|| "undefined".to_owned(), |code| format!("{code:?}"))
}

fn reports() {
    use roles::{SELECTION_ERRORS, Unresolved, preflight_exclusions};

    // Named like the selection program's final steps.
    println!("export const unresolved = {{");
    for why in [
        Unresolved::Unknown,
        Unresolved::Missing,
        Unresolved::Ambiguous,
    ] {
        println!("  {why:?}: {:?},", roles::unresolved(why));
    }
    println!("}} as const;");
    println!("export const candidatesMember = {:?};", roles::CANDIDATES);
    let keys = [false, true].map(roles::binding_key_allowed);
    println!("export const bindingKeyAllowed = {keys:?} as const;");
    let stops = [false, true].map(|present| optional_code(roles::binding_stop(present)));
    println!(
        "const bindingStops = [{}, {}] as const;",
        stops[0], stops[1]
    );
    println!("export function bindingStop(present: boolean) {{");
    println!("  return bindingStops[Number(present)];");
    println!("}}");
    println!("const preflightStops = [");
    for bits in 0..4 {
        let codes = [false, true].map(|excluded| {
            optional_code(roles::preflight_stop(
                bits & 2 != 0,
                bits & 1 != 0,
                excluded,
            ))
        });
        println!("  [{}, {}],", codes[0], codes[1]);
    }
    println!("] as const;");
    println!("export function preflightStop(");
    println!("  withdrawn: boolean,");
    println!("  oversized = false,");
    println!("  excluded = false,");
    println!(") {{");
    println!("  const index = 2 * Number(withdrawn) + Number(oversized);");
    println!("  return preflightStops[index][Number(excluded)];");
    println!("}}");
    println!(
        "export const unusableAdvice = {:?};",
        roles::UNUSABLE_ADVICE
    );
    println!("export function providerRefusal(code: string) {{");
    println!("  switch (code) {{");
    for code in SELECTION_ERRORS {
        if let Some(action) = terminal::provider_refusal(code) {
            println!("    case {code:?}:");
            println!("      return \"{action:?}\" as const;");
        }
    }
    println!("    default:");
    println!("      return undefined;");
    println!("  }}");
    println!("}}");
    println!("const excluded = {{");
    println!("  bindingPreflight: new Set([");
    for code in preflight_exclusions(true) {
        println!("    \"{code}\",");
    }
    println!("  ]),");
    let operation = preflight_exclusions(false).collect::<Vec<_>>();
    println!("  operationPreflight: new Set({operation:?}),");
    println!("}};");
    println!("export function forbiddenReport(role: keyof typeof excluded, code: string) {{");
    println!("  return excluded[role].has(code);");
    println!("}}");
}
