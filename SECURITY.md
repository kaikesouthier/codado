# Security policy

codado runs an AI model's tool calls on your machine: it reads and writes files and runs commands.
The daemon is the trust boundary (README, [Security model](README.md#security-model)), so a way
around it is a security bug: a call that runs without the permission its mode requires, a file
outside the allowed paths, a secret that reaches a model, a log or another host, or a local
connection the daemon should refuse.

## Reporting a vulnerability

Please report it privately through GitHub: **Security › Report a vulnerability** on this
repository (private vulnerability reporting). Do not open a public issue.

Include what you need to show the problem: the version (`codado version`), the OS, the steps or a
proof of concept, and what you expected instead. You should get an answer within a week. Once a fix
is out, the advisory is published with credit to you, unless you prefer otherwise.

## Supported versions

codado is at 0.x: fixes go into the latest release only. Upgrade with `codado upgrade` or the latest
installer.
