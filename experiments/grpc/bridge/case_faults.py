#!/usr/bin/env python3
"""Deliberate faults that tests/cases must notice, each by one case that passes without it.
Run as faults.py is.

    python3 case_faults.py [NAME ...]        all of them, or only those named
"""
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "adapter"))
import faults  # noqa: E402

ADAPT = "../adapter/src/adapt.rs"
CONNECT = "../adapter/src/connect.rs"

faults.ADAPTER = HERE
faults.FAULTS = [
    faults.Fault(name, ["--test", "cases"], case, file, text, faulty)
    for name, case, file, text, faulty in [
        # every request carries a field that nobody gave
        (
            "wrong-request",
            "G-251",
            "../adapter/src/call.rs",
            ".encode(dst)\n",
            ".encode(dst)\n"
            "                .map(|()| prost::bytes::BufMut::put_slice(dst, &[0x78, 1]))\n",
        ),
        # the server's own status is reported as an outcome nobody knows
        (
            "wrong-outcome",
            "G-239",
            "src/lib.rs",
            "=> coded(STATUS),",
            "=> InvocationError::execution_failed(),",
        ),
        (
            "value-twice",
            "G-363",
            "src/lib.rs",
            "Event::Output(value) => sink.send(value).await?,",
            "Event::Output(value) => {\n"
            "                sink.send(value.clone()).await?;\n"
            "                sink.send(value).await?\n"
            "            }",
        ),
        (
            "value-lost",
            "G-363",
            "src/lib.rs",
            "Event::Output(value) => sink.send(value).await?,",
            "Event::Output(_) => {}",
        ),
        # the credentials of one server go to the one that context puts in its place
        (
            "credential-elsewhere",
            "G-346",
            "src/context.rs",
            "!target.unsettled && key.eq_ignore_ascii_case(&target.server)",
            '!target.unsettled && key.starts_with("grpc")',
        ),
        # the address the host supplies becomes the name in TLS, or the authority
        (
            "address-as-name",
            "G-251",
            CONNECT,
            ".connect(tls.name.clone(), tcp)",
            ".connect(\n"
            "                        (self.addresses.as_ref())\n"
            "                            .and_then(|of| of(&self.to))\n"
            "                            .map_or_else(|| tls.name.clone(), |at| at.ip().into()),\n"
            "                        tcp,\n"
            "                    )",
        ),
        (
            "address-as-authority",
            "G-251",
            CONNECT,
            'format!("{scheme}://{}", self.to)\n',
            "self.addresses.as_ref().and_then(|of| of(&self.to))\n"
            '            .map_or_else(|| format!("{scheme}://{}", self.to), '
            '|address| format!("{scheme}://{address}"))\n',
        ),
        # What a binding's `input` and `output` do to the values.
        (
            "input-expression-ignored",
            "G-271",
            ADAPT,
            'Input::Expression(text) => self.evaluate("input", text, value, None),',
            "Input::Expression(_) => Ok(value.cloned()),",
        ),
        (
            "output-expression-ignored",
            "G-326",
            ADAPT,
            'Some(text) => self.evaluate("output", text, Some(&value), self.metadata.as_ref()),',
            "Some(_) => Ok(Some(value)),",
        ),
        (
            "one-evaluation-for-a-stream",
            "G-312",
            "../adapter/src/call.rs",
            "            Ok(Ok(Some(value))) => value,",
            "            Ok(Ok(Some(_))) if received > 1 => continue,\n"
            "            Ok(Ok(Some(value))) => value,",
        ),
        (
            "map-member-lost",
            "G-272",
            ADAPT,
            "object.extend(supplied.map(|supplied| (name, supplied)));",
            "object.extend(supplied.filter(|_| object.is_empty()).map(|supplied| (name, supplied)));",
        ),
        (
            "taken-member-stays-in-the-rest",
            "G-275",
            ADAPT,
            "                        rest.remove(taken.as_str());",
            "                        let _ = taken;",
        ),
        (
            "map-not-judged",
            "G-283",
            "../adapter/src/resolve.rs",
            "        adaptation.fits(&method.input())?;\n",
            "",
        ),
        (
            "shared-json-name-missed",
            "G-426",
            ADAPT,
            "editions::json_name(field).0 == slot",
            "field.json_name() == slot",
        ),
        (
            "two-slots-one-field",
            "G-284",
            ADAPT,
            "if !taken.insert(number(request, slot).map_err(ResolveError::Slot)?) {",
            "if taken.insert(number(request, slot).map_err(ResolveError::Slot)?) && false {",
        ),
        (
            "input-failure-swallowed",
            "G-307",
            ADAPT,
            'Input::Expression(text) => self.evaluate("input", text, value, None),',
            'Input::Expression(text) => Ok(self.evaluate("input", text, value, None).unwrap_or(None)),',
        ),
        (
            "output-failure-swallowed",
            "G-320",
            ADAPT,
            'Some(text) => self.evaluate("output", text, Some(&value), self.metadata.as_ref()),',
            'Some(text) => Ok(self.evaluate("output", text, Some(&value), self.metadata.as_ref()).unwrap_or(None)),',
        ),
        (
            "metadata-withheld",
            "G-428",
            ADAPT,
            'Some(text) => self.evaluate("output", text, Some(&value), self.metadata.as_ref()),',
            'Some(text) => self.evaluate("output", text, Some(&value), None),',
        ),
        (
            "protocol-headers-shown",
            "G-427",
            ADAPT,
            ".filter(|name| host::check_key(name.as_str(), is_binary(name)).is_ok())",
            ".filter(|name| host::check_key(name.as_str(), is_binary(name)).is_ok() || !is_binary(name))",
        ),
        (
            "joined-binary-not-split",
            "G-429",
            ADAPT,
            "(text.split(','))",
            "std::iter::once(text)",
        ),
        # the runner's own: the server resets before a caller that has gone is heard of. Only the
        # caller stands still, so the connection reads the server's reset first
        (
            "caller-gone-unheard",
            "G-378",
            "tests/cases/run.rs",
            "                // The call may have ended here before its reset is out, so that is no sign.\n"
            "                if gone\n"
            "                    && !watch.server.rpcs().is_empty()\n"
            "                    && !watch.until(BEFORE, Watch::given_up).await\n"
            "                {\n"
            "                    wrong.push(format!(\n"
            "                        \"step {at}: the server got no reset from a caller that has gone\"\n"
            "                    ));\n"
            "                }\n"
            "                watch.server.tell(&json!({\"server\": does}));\n",
            "                watch.server.tell(&json!({\"server\": does}));\n"
            "                if gone {\n"
            "                    tokio::time::sleep(Duration::from_millis(300)).await;\n"
            "                }\n",
        ),
        # the reset of a caller that has gone never reaches the record
        (
            "reset-unseen",
            "G-378",
            "../go-peer/cases.go",
            "\t\t\t\ttell(\"reset\", map[string]any{\"stream\": stream.id, \"code\": frame.ErrCode.String()})\n",
            "\t\t\t\t_ = frame.ErrCode\n",
        ),
    ]
]

if __name__ == "__main__":
    sys.exit(faults.main())
