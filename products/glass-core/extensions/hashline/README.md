# Hashline extension

Hashline provides content-anchored line edits. It is optional; native revision-based
read, edit, and write tools remain available in the core.

```toml
extensions = ["python3 /path/to/glass-core/extensions/hashline/hashline.py"]
```

## Read and edit

`hl_read` returns line numbers and content hashes. Use the returned anchors in
`hl_edit` operations instead of reproducing the original text. For example:

```json
{"path":"src/a.rs","ops":[
  {"op":"replace","line":"2:aa5282df","text":"    println!(\"updated\");"},
  {"op":"insert","after":"2:aa5282df","text":"    // reviewed"}
]}
```

The example anchors are illustrative; obtain actual anchors from the current
`hl_read` result. Replace, insert, and delete operations validate against the
pre-edit file. A stale anchor rejects the batch before writing. Writes use a
same-directory temporary file and replacement. Untouched line endings are retained.

Anchors detect changes to the referenced lines. They are distinct from the native
file tool's whole-file revision check. Atomic replacement does not coordinate
with external writers, which can still race the final write.

## Concurrency and access

`hl_read` declares parallel execution and `hl_edit` declares keyed execution in
the extension manifest. The current host parses those declarations but executes
extension calls inline in request order, so concurrent hashline calls do not
overlap.

Enable the extension only after reviewing its code and applicable permissions.
See [Native tools](../../docs/tools.md) for revision-based edits and diagnostics.
