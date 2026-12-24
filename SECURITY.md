# Security policy

## Reporting a vulnerability

Please do not open a public issue for a suspected vulnerability or a report that
contains private workspace data. Use the repository's **Security → Report a
vulnerability** flow (GitHub private vulnerability reporting) so maintainers can
coordinate a fix and disclosure.

Include the affected version, the API or file format involved, a minimal
reproduction if possible, and the impact you expect. Never attach real API
tokens, private memories, or full local workspaces.

## Supported versions

Security fixes are prepared against the latest published release. The library
is a local, single-writer memory layer: `scope`, `holder`, and `visible_to` are
host-supplied labels, not an identity or process-isolation boundary. Reports
should distinguish violations of the documented API boundary from a host that
deliberately gives untrusted code direct filesystem access.

## Release verification

Published source archives are identified by the Git tag, the crates.io SHA-256
checksum, and the matching commit embedded in `.cargo_vcs_info.json`. The
project does not currently publish prebuilt binaries or signed tags; do not
trust a binary or checksum obtained from an unaffiliated mirror.
