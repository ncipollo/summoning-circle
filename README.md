# summoning-circle
Summon your processes and grant them (near) immortality!

This CLI tool allows you to define processes you want to keep alive via a simple configuration. It exists primarily because I don't like interacting directly with `launchctl` 😅.

## Installing as a launch agent

summoning-circle can be installed to launchd on macOS so it launches at startup (then takes over supervising your processes).

```bash
summoning-circle install
```

To stop and remove the agent:

```bash
summoning-circle uninstall
```

`install` and `uninstall` are macOS-only; on other platforms they exit with an error.

<details>
<summary>Technical details</summary>

On macOS, `summoning-circle install` registers a `com.ncipollo.summoning-circle` launchd user agent that runs `summoning-circle run` at login and restarts it if it ever exits, so the circle itself can never die.

This writes `~/Library/LaunchAgents/com.ncipollo.summoning-circle.plist`, pointing at the current executable's absolute path, and loads it with `launchctl`. If `--config <PATH>` was passed to `install`, that flag is baked into the agent so it's used on every future launch. Logs go to `~/.summoning-circle/logs/agent.out.log` and `agent.err.log`.

While running, the supervisor checks these two files at startup and hourly. Once a file passes 64 KiB, it is copied to a dated archive in `logs/.agent-archive/` (at most once a day, or again if it reaches 10 MiB) and truncated to its newest 64 KiB or so, so you can still tail it. Each archive holds at most 10 MiB, consecutive archives can repeat a little output, and archives more than 7 days old are deleted.

Check status with:

```bash
launchctl print gui/$(id -u)/com.ncipollo.summoning-circle
```

</details>

## Configuration

`summoning-circle` reads a config file listing the processes it should manage. Changes to the config file will automatically be detected and picked up by `summoning-circle`.

By default it looks for `~/.summoning-circle/config.toml`. Pass `--config <PATH>` to use a
different file instead.

Each process is declared as a `[[process]]` entry, tagged by `type`, either `shell` (a command
launched and kept alive by holding its child process) or `daemon` (software with its own
start/stop/status commands, controlled through them instead of OS signals):

```toml
[[process]]
name = "api"
type = "shell"
command = "cargo run --release"
cwd = "/Users/me/src/api"          # optional, defaults to the user's home directory
env = { RUST_LOG = "info" }         # optional

[[process]]
name = "tunnel"
type = "shell"
command = "ssh -N -L 5432:localhost:5432 db-host"

[[process]]
name = "postgres"
type = "daemon"
start = "pg_ctl start"
stop = "pg_ctl stop"
status = "pg_ctl status"
```

`type = "shell"`:

| Field     | Required | Description                                    |
| --------- | -------- | ------------------------------------------------ |
| `name`    | yes      | Unique identifier for the process                |
| `command` | yes      | Shell command used to launch the process         |
| `cwd`     | no       | Working directory for the command                |
| `env`     | no       | Extra environment variables for the command      |

`type = "daemon"`:

| Field    | Required | Description                                                |
| -------- | -------- | ------------------------------------------------------------ |
| `name`   | yes      | Unique identifier for the process                            |
| `start`  | yes      | Command that launches the daemon                             |
| `stop`   | yes      | Command that shuts the daemon down                           |
| `status` | yes      | Command whose exit code reports liveness: 0 alive, non-zero dead |

## Process logs

Each process has its own directory, `~/.summoning-circle/logs/<name>/`. Files are dated in
local time, and files more than 7 days old are deleted. Cleanup runs hourly while the
supervisor is running.

To find or read a process's latest log:

```bash
summon logs path api          # print the path of the latest log file
summon logs tail api          # show the last 10 lines
summon logs tail api -n 100 -f  # show the last 100, then follow new output
```

Output is passed through byte for byte, so color in the log shows in your terminal.

**Color.** Because output goes to a log, not a terminal, many tools would leave it plain.
Processes (and daemon `start` and `stop` commands) are therefore given `FORCE_COLOR=1`,
`CLICOLOR_FORCE=1` and `CARGO_TERM_COLOR=always`, plus `TERM=xterm-256color` if `TERM` is
unset. Variables the supervisor already has are left alone. Tools that ignore these keep
logging plain text. To turn this off:

- Shell processes: set `env = { NO_COLOR = "1" }`, or override a single variable in `env`.
- Daemons: start the command with `unset FORCE_COLOR CLICOLOR_FORCE CARGO_TERM_COLOR;`.
- Everything: run the supervisor with `NO_COLOR` set.

**Shell processes.** The supervisor captures their output and writes it to
`<name>.YYYY-MM-DD.log`, moving to a new file when the date changes, without restarting the
process. When a day's file reaches 10 MiB it is renamed to `<name>.YYYY-MM-DD.1.log`,
replacing any earlier one.

Because output passes through the supervisor, a shell process left running after a
supervisor crash can get a broken pipe when it next writes. The next supervisor stops and
relaunches leftover processes.

**Daemons.** A daemon can outlive the supervisor, so its output (including `stop` output) goes
straight to `<name>.log`. The supervisor copies that into `<name>.YYYY-MM-DD.log` and empties
it: at the first hourly check without an archive for the day, and again whenever it has
reached 10 MiB. Note that:

- An archive is dated when it was made, so it can hold the previous day's output.
- Each day's archive keeps at most the newest 10 MiB. The live file can exceed that between
  checks.
- Output written while a file is being copied can be lost.
- Logs a daemon writes by its own means are not managed.

Older versions wrote to `~/.summoning-circle/logs/<name>.log`, outside the process
directories. Those files are no longer written to or cleaned up, so delete them once you no
longer need them.
