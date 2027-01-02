# Shared SSH connections

Status: built: `ssh` and `scp` in every shell, `plink` and `pscp` on Windows, passwords, one jump
host. Crate: `crates/codado-ssh`; started by `crates/codado/src/ssh.rs`.

Agents reach servers by typing `ssh` in the shell. Each of those commands used to open its own
connection and sign in again: seconds per command, and with many agents at once enough sign-ins
for a server to refuse them (`MaxStartups`) or to block the address. Now they share one.

## What agents see

Nothing new. There is no tool and no text in the context: they type `ssh` and `scp` as before, with
the same output, exit codes, stdin and permission prompts (the safety limits read the command line,
which has not changed).

- Bash and sh (Git Bash on Windows): the daemon writes small scripts, `ssh` and `scp`, to
  `<data>/ssh` and puts that folder first on `PATH` in the command.
- PowerShell and cmd: `<data>/ssh/win` holds `ssh.exe`, `scp.exe`, `plink.exe` and `pscp.exe`, and is
  first on the `PATH` the shell is started with (the person's own `PATH` and profile are not
  touched). They are hard links to the codado program, which looks at the name it was started by
  (`win.rs`). Real programs, because a batch file in between would change quoting, binary pipes and
  exit codes, and `&`, `Start-Process`, Python and others find them too. Git Bash gets
  `<data>/ssh/putty` instead, with `plink` and `pscp` only: it would translate the arguments of our
  `ssh.exe`, and not those of its own. So an `ssh` in a PowerShell started from Git Bash is not shared.
- What goes to the real `ssh` from Git Bash is the command that was typed, to the last backslash
  (Cygwin programs read a Windows command line in their own way: `shim.rs`, `pass`). Commands over
  15,000 characters go there straight from the script, since a Windows command line may not hold them.
- Folders with stand-ins have a file `.codado-ssh`, so that two codados on one `PATH` pass each other over.
- Each name exists only when the real program was on `PATH` when the daemon started, so `where plink`
  tells the truth. A full path to the real program runs the real program.
- The stand-in passes the command to the daemon over a local connection (`CODADO_SSH` holds its
  address and a secret made at each start). The daemon proves first that it knows the secret; whoever
  else listens there hears nothing. The stand-in asks `ssh -G` only about its own command and the jump
  host that one names.
- Anything the daemon does not do itself goes to the real program, with the command line exactly as it
  was given, before anything ran: terminals, forwarding, keys with a passphrase, options not on a
  short list (`args.rs`, `config.rs`, `putty.rs`), a server seen for the first time, a host key that
  changed. Stopping the stand-in stops the real program it started.
- What a target means is asked of the real `ssh -G`, so `~/.ssh/config` counts. Kept for a minute,
  or until a configuration file changes (not one that an `Include` names).
- Also left to the real `ssh` when the configuration asks for it: forwarding of ports, the agent or X11,
  a terminal, a tunnel, a local command, a certificate beside the key, an `IdentityFile` with `%h` and
  the like. `SendEnv` is done here.
- A key agent with keys: the real `ssh` offers those first, and on some servers the key decides who one
  is. So those commands are its own, unless `IdentitiesOnly` is set. An empty or absent agent is no matter.

## Connections (`pool.rs`)

- One per server, user and key; 8 commands at once on each and up to 4 connections, opened one
  after the other. A server that allows fewer commands is given fewer. A command waits up to 30 s
  for a place, then uses the real `ssh`.
- Closed after 5 minutes without use. A dead one is replaced; a command that was running on it
  ends with exit code 255 and is never run a second time.
- A refused key is final when the command says `IdentitiesOnly`. After 3 refusals in a row nobody
  tries that server for a minute, and the agents are told why. Counted per server, user and key (or
  password), whatever else two commands differ in. Without `IdentitiesOnly` the real `ssh` gets its
  turn, and for a minute the key is not shown twice.
- A server that lets the user in and takes no command is left to the real `ssh` for a minute.
- Host keys: only an exact match with the user's `known_hosts` is accepted. Files with `@revoked`
  or `@cert-authority` lines are left to the real `ssh`. With `StrictHostKeyChecking=no` any key is
  accepted only when the user's own file is `/dev/null` and no file has one for the server.
- What a server or program says around a sign-in is not repeated for each command (OpenSSH's own
  sharing does the same).

## Jump hosts

`-J` and `ProxyJump` with one host: the daemon keeps a connection to that host too and opens the
next one through it. What the jump host's name means is asked of `ssh -G` the way `ssh` asks it (only
`-F` is handed on). Both host keys are checked. More than one jump, or `ProxyCommand`: the real `ssh`.

## Passwords (`secret.rs`)

From `plink`/`pscp` `-pw` and `-pwfile`, and `sshpass -p`, `-e`, `-f` around `ssh` in Bash. A password in a pipe (`-f <(...)`) is the real program's.

- A connection made with a password is used only by commands that give the same password for the same
  server and user. To compare, the daemon keeps a hash with a key made at its start, never the
  password.
- The password goes from the stand-in to the daemon over the local connection, in a message of its
  own, is shown to the server once and wiped. It is in no log, error, file or message to the model.
  (One copy is out of reach: the SSH library does not wipe what it sent as the answer to a prompt.)
- `sshpass -p` becomes `-e` in our script, so the password leaves the process list sooner.
- It is shown only to a server whose host key is on record or named with `-hostkey`, and only in
  answer to a question for a password; any other question (a code) is the real program's.
- Refused: no second try with the real program, same words and exit code as from it. After 3
  refusals that password rests for a minute, like a key. Another password is tried at once. When a key
  agent has keys, the real program gets its turn, since a key may still do.

## PuTTY (`putty.rs`, `pscp.rs`)

- Options understood: `-ssh -batch -P -l -pw -pwfile -i -hostkey -load -C -T -noagent -m`, and for
  `pscp` also `-r -p -q -ls -sftp -unsafe`.
- Saved sessions and "Default Settings" are read from the registry (never written), and left to the
  real program when they ask for more than an address, a user and a key (a proxy, forwarding, logging).
  The stand-in reads, not the daemon: it sees the same registry as the real program it stands for.
- Host keys: `-hostkey` (SHA-256 or a whole key) or PuTTY's own list, exact match only.
- With keys in Pageant and no key file named, the command is the real program's.
- `.ppk` keys without a passphrase, versions 2 and 3.
- `pscp` is the real program: it copies, and only its connection is ours. PuTTY's programs can take over
  a connection another one serves on a named pipe (`-share`); the stand-in serves such a pipe under a
  random name for that one `pscp`, and passes the transfer to the daemon.

## Switching it off

```toml
[ssh]
share = false
```

in config.toml, from the next start of the daemon.

## Later

`sshpass scp`; several jump hosts; file tools that work on a server.

## Tests

`cargo nextest run -p codado-ssh` runs against an SSH server in the test process;
`cargo nextest run -p codado -E 'test(/^shared_ssh::/)'` runs an agent's command through the whole
program; `-E 'test(/^shared_ssh_windows::/)'` runs PowerShell and cmd scripts twice, with the real
programs and with ours, and compares everything they print. With a password on a server of your own:
`scripts/ssh-password-check.ps1` (it asks for the password and keeps it to itself). By hand: `cargo run -p codado-ssh --example front <folder> <codado program>`.

## Measured

Against a real server (Debian 13, default `sshd` limits, signed in with a key) from Windows:

| | each on its own | shared |
|---|---|---|
| 10 `ssh` in a row, PowerShell | 32.4 s | 6.2 s |
| 10 `plink` in a row, PowerShell | 28.8 s | 5.8 s |
| 10 `ssh` in a row, Git Bash | 31.4 s | 6.9 s |
| 32 `ssh` at once, each 1 s of work | 24 answers, 8 refused | 32 answers in 5 s, 4 s once connected |

Not tried: PowerShell 7, a real `sshpass` (a script plays it in the tests), Linux.
