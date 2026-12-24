//! Texts made to cost much for their size, by what they have too much of.

pub fn texts(size: usize) -> Vec<(&'static str, String)> {
    let fill = |head: &str, piece: &dyn Fn(usize) -> String, tail: &str| {
        let mut text = head.to_owned();
        for index in 0.. {
            let piece = piece(index);
            if text.len() + piece.len() + tail.len() > size {
                break;
            }
            text += &piece;
        }
        text + tail
    };
    // Leaves out the numbers that protobuf keeps.
    let number = |i: usize| if i < 18_999 { i + 1 } else { i + 1_001 };
    let deep = |open: &str, close: &str, depth: usize| {
        format!(
            "option (o) = {}{{ }}{};",
            open.repeat(depth),
            close.repeat(depth)
        )
    };
    // Half of the text is one name, or the fields of one message.
    let (long, wide) = (&"x".repeat(size / 2), size / 60);
    let descriptor = "import \"google/protobuf/descriptor.proto\";";
    let extend = "message O { extensions 1 to 9; extend O { repeated O o = 1; } \
                      repeated int32 i = 10; optional O p = 11; } \
                      extend google.protobuf.FieldOptions { optional O o = 5000; }";
    let open = "import \"google/protobuf/descriptor.proto\"; message O { repeated O o = 1; \
                    repeated int32 i = 2; } extend google.protobuf.FileOptions { repeated O o = 5000; } ";
    vec![
        (
            "messages",
            fill("", &|i| format!("message M{i} {{}}\n"), ""),
        ),
        (
            "fields",
            fill(
                "message M {",
                &|i| format!("optional M a{i} = {};\n", number(i)),
                "}",
            ),
        ),
        (
            "one name",
            fill("message M {", &|_| "optional M a = 1;".into(), "}"),
        ),
        (
            "ranges",
            fill(
                "message M {",
                &|i| format!("reserved {};", 2 * number(i)),
                "}",
            ),
        ),
        (
            "fields and ranges",
            fill(
                "message M {",
                &|i| format!("optional M a{i} = {}; reserved {};", 2 * i + 1, 2 * i + 2),
                "}",
            ),
        ),
        (
            "enum values",
            fill("enum E {", &|i| format!("A{i} = {i};"), "}"),
        ),
        (
            "aliases",
            fill(
                "enum E { option allow_alias = true;",
                &|i| format!("A{i} = 0;"),
                "}",
            ),
        ),
        (
            "options",
            fill(
                "message M {",
                &|i| format!("optional M a{i} = {} [deprecated = true];", number(i)),
                "}",
            ),
        ),
        (
            "editions",
            fill(
                "edition = \"2024\"; message M {",
                &|i| format!("M a{i}b = {}; reserved r{i}b;", number(i)),
                "}",
            ),
        ),
        (
            "features",
            fill(
                "edition = \"2023\"; message M {",
                &|i| {
                    format!(
                        "map<string, string> a{i} = {} [features.utf8_validation = NONE];",
                        number(i)
                    )
                },
                "}",
            ),
        ),
        (
            "extensions",
            fill(
                "message M { extensions 1 to max; } extend M {",
                &|i| format!("optional M a{i} = {};", number(i)),
                "}",
            ),
        ),
        (
            "nested",
            fill(
                "",
                &|i| {
                    format!(
                        "message M{i} {{ {} {} }}",
                        "message N {".repeat(30),
                        "}".repeat(30)
                    )
                },
                "",
            ),
        ),
        (
            "option values",
            fill(
                open,
                &|_| "option (o) = { i: [1, 2, 3] o { o { i: 1 } } };".into(),
                "",
            ),
        ),
        (
            "one option value",
            fill(
                &format!("{open} option (o) = {{"),
                &|_| "o { i: 1 }".into(),
                "};",
            ),
        ),
        ("option depth", format!("{open} {}", deep("{ o ", "}", 99))),
        ("depth", fill("", &|_| "{".into(), "")),
        ("brackets", fill("", &|_| "[ ] ".into(), "")),
        (
            "comments",
            fill("", &|_| "/* */ // \n".into(), "message M {}"),
        ),
        ("errors", fill("", &|_| "message ".into(), "")),
        ("no tokens", fill("", &|_| "$".into(), "")),
        (
            "strings",
            fill("option java_package = ", &|_| "\"a\" ".into(), ";"),
        ),
        (
            "escapes",
            fill("option java_package = \"", &|_| "\\q".into(), "\";"),
        ),
        (
            "methods",
            fill(
                "message M {} service S {",
                &|i| format!("rpc A{i}(M) returns (M);"),
                "}",
            ),
        ),
        (
            "scopes",
            fill(
                "package a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a; message M {",
                &|i| format!("optional a.a.a.M b{i} = {};", number(i)),
                "}",
            ),
        ),
        (
            "oneofs",
            fill(
                "message M {",
                &|i| format!("oneof o{i} {{ int32 a{i} = {}; }}", number(i)),
                "}",
            ),
        ),
        (
            "long package",
            fill(
                &format!("package {long};"),
                &|i| format!("message M{i} {{}}\n"),
                "",
            ),
        ),
        (
            "long message",
            fill(
                &format!("message {long} {{"),
                &|i| format!("message M{i} {{}}\n"),
                "}",
            ),
        ),
        (
            "long name in options",
            fill(
                &format!("{descriptor} message {long} {{ {extend} optional bool a = 1 ["),
                &|_| "(o).p.i = 1,".into(),
                "deprecated = true]; }",
            ),
        ),
        (
            "long name in an option value",
            fill(
                &format!("{descriptor} message {long} {{ {extend} optional bool a = 1 [(o) = {{"),
                &|_| "[O.o]{i:1}".into(),
                "}]; }",
            ),
        ),
        (
            "option of many fields",
            fill(
                &format!(
                    "{descriptor} message O {{ {} }} extend google.protobuf.FileOptions {{ optional O o = 5000; }} option (o) = {{",
                    (0..wide)
                        .map(|i| format!("repeated int32 a{i} = {};", number(i)))
                        .collect::<String>()
                ),
                &|_| format!("a{}:1 ", wide - 1),
                "};",
            ),
        ),
    ]
}
