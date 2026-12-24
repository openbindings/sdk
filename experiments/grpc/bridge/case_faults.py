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
    ]
]

if __name__ == "__main__":
    sys.exit(faults.main())
