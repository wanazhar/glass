# glass-net-policy

Shared egress destination policy for the Glass host stack. Agent-reachable
HTTP clients use this crate to decide whether a resolved socket address may be
used for an outbound connection.

The public surface is `is_public_ip`. It rejects loopback, unspecified,
private, shared-address, link-local, multicast, broadcast, documentation,
benchmarking, protocol-transition, and other non-global IPv4 or IPv6 address
space. IPv4-mapped, IPv4-compatible, IPv4-translated, and NAT64 forms are
classified by their embedded IPv4 destination before a connection is
attempted.

The crate performs no network access and does not resolve names. Callers must
inspect every address returned by their single DNS resolution and then connect
only to the vetted socket addresses, so a later resolver or proxy cannot
substitute a different destination.

The crate is part of the root Cargo workspace and shares its version and
lockfile. It has no binary.
