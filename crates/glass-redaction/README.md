# glass-redaction

Shared diagnostic redaction for the Glass host stack. `glass-core` and
`glass-marble` both write local JSONL diagnostic journals — full model
requests, tool calls with their arguments and environments, approval
decisions, routing choices, and notification delivery — and every record
passes through this crate before it is serialized.

Redaction happens at the logging layer rather than by trusting each callsite
to remember what is sensitive. It covers API keys, bearer and provider tokens,
authorization headers and cookies, passwords, pairing and owner codes,
presigned URL query strings, private keys, and common personal-data shapes
(email addresses, phone numbers, payment card numbers). Values present in
sensitive process environment variables are also replaced verbatim wherever
they appear inside otherwise free text. The patterns are deliberately
conservative: a false positive loses one debugging detail, while a false
negative writes a credential to disk.

The crate is part of the root Cargo workspace and shares its version and
lockfile. It has no binary and no network access; the public surface is
`redact_value` for structured JSON and `redact_text` for free-form strings.
