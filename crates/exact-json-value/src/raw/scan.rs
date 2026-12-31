//! Transient projection for hosts retaining their own exact input text.
use super::{Arena, Limits};

/// Private Wasm ABI. Mode 0 checks, 1 projects ordinary members, 2 projects
/// envelope members, 3 also projects the single named child envelope.
/// Mode 3 inserts the child section offset (zero if absent) after status.
/// Duplicate policy 0 preserves, 1 checks the root and
/// named envelopes, 2 checks everywhere. Refusals are `[code, UTF-16 offset]`.
/// Success is `[0]` followed by repeated `(value start, end, name length, name units)` records.
/// No value bytes or retained handles cross back to the caller.
pub fn scan_for_host(
    text: String,
    depth: usize,
    duplicates: u32,
    mode: u32,
    names: &[String],
) -> Vec<u32> {
    let limits = Limits {
        max_depth: depth,
        max_nodes: u32::MAX as usize,
    };
    let envelopes = (mode >= 2).then_some(names);
    let mut arena = Arena::new(Box::default());
    let parsed = arena.parse_into(&text, limits, envelopes, duplicates != 0);
    arena.source = text.into_boxed_str();
    if duplicates != 0 {
        for &(object, key) in &arena.duplicates {
            let id = object as usize;
            if duplicates == 2
                || id == 0
                || (arena.nodes[id].parent == 0
                    && arena.member_names(0).is_some()
                    && envelopes.is_some_and(|fields| {
                        arena
                            .string(id - 1)
                            .is_some_and(|name| fields.iter().any(|f| f == name))
                    }))
            {
                let at = arena.nodes[key as usize].span.start;
                return vec![3, arena.source[..at].encode_utf16().count() as u32];
            }
        }
    }
    if let Err(error) = parsed {
        let code = match error.code {
            "depth-limit" => 2,
            "string-control" => 4,
            _ => 1,
        };
        let mut end = error.offset;
        while !arena.source.is_char_boundary(end) {
            end -= 1;
        }
        return vec![code, arena.source[..end].encode_utf16().count() as u32];
    }
    let mut result = vec![0];
    if mode != 0 {
        let Some(keys) = arena.member_names(0) else {
            return vec![1, 0];
        };
        if mode == 3 {
            result.push(0);
        }
        project(&arena, keys, &mut result);
        if mode == 3
            && let [name] = names
            && let Some(&key) = keys
                .iter()
                .find(|&&key| arena.string(key as usize) == Some(name))
            && let Some(inner) = arena.member_names(key as usize + 1)
        {
            result[1] = result.len() as u32;
            project(&arena, inner, &mut result);
        }
    }
    result
}

fn project(arena: &Arena, keys: &[u32], result: &mut Vec<u32>) {
    // Source-order traversal keeps offset conversion linear even for
    // wide objects containing non-BMP strings.
    let (mut byte, mut units) = (0, 0);
    let mut offset = |end| {
        units += arena.source[byte..end].encode_utf16().count() as u32;
        byte = end;
        units
    };
    for &key in keys {
        let span = &arena.nodes[key as usize + 1].span;
        let name = arena.units(key as usize).expect("member name");
        result.extend([offset(span.start), offset(span.end), name.len() as u32]);
        result.extend(name.into_iter().map(u32::from));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_selected_objects_reset_the_budget() {
        let frame = |s: &str| scan_for_host(s.into(), 1, 1, 2, &["error".into()]);
        assert_eq!(frame(r#"{"e\u0072ror":{"d":[0]},"x":[]}"#)[0], 0);
        assert_eq!(frame(r#"{"a":1,"a":[[!"#), [3, 7]);
        assert_eq!(frame(r#"{"error":{"a":1,"a""#)[0], 3);
        assert_eq!(frame(r#"{"a":1,"a":2}!"#)[0], 3);
        assert_eq!(frame(r#"{"x":[{"a":4"#)[0], 2);
        for text in [
            r#"{"x":[[]]}!"#,
            r#"{"error":{"d":[[]]}}!"#,
            r#"{"error":[[]]}"#,
            r#"{"error":{},"x":[[]]}"#,
            r#"{"error":{"error":{"d":[]}}}"#,
        ] {
            assert_eq!(frame(text)[0], 2, "{text}");
        }
        assert_eq!(frame(r#"{"error":{"a":0,"\u0061":1}}"#)[0], 3);
        assert_eq!(frame(r#"{"x":{"a":0,"\u0061":1}}"#)[0], 0);
        assert_eq!(frame(r#"{"error":{},"e\u0072ror":1}"#)[0], 3);
    }
    #[test]
    fn host_positions_and_exact_names() {
        let check = |s: &str| scan_for_host(s.into(), 3, 2, 2, &[]);
        assert_eq!(
            check(r#"{"😀":1,"\ud800":2}"#),
            [0, 6, 7, 2, 0xd83d, 0xde00, 17, 18, 1, 0xd800]
        );
        assert_eq!(check(r#"{"😀":1,"😀":2}"#), [3, 8]);
        assert_eq!(check(r#"{"😀":1}!"#), [1, 8]);
        assert_eq!(check(r#"{"x":{"a":0,"a":1}}"#), [3, 12]);
    }
}
