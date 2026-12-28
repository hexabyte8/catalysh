# catalysh

**A CLI for Cisco Catalyst Center**

![CI](https://github.com/hexabyte8/catalysh/actions/workflows/ci.yml/badge.svg)
[![crates.io](https://img.shields.io/crates/v/catalysh.svg)](https://crates.io/crates/catalysh)

---

## What is catalysh?

catalysh is a command-line interface for [Cisco Catalyst Center](https://www.cisco.com/site/us/en/products/networking/catalyst-center/index.html) (formerly DNA Center) that wraps the Catalyst Center REST API in a familiar, shell-like experience. It runs in either a persistent interactive REPL or as a one-liner command — the same binary, the same subcommands, whichever fits your workflow. All commands support a `-o json` flag so output can be piped directly to `jq`, shell scripts, or monitoring pipelines.

---

## Installation

### From crates.io

```bash
cargo install catalysh
```

### Build from source

```bash
git clone https://github.com/hexabyte8/catalysh.git
cd catalysh
cargo install --path .
```

Requires Rust stable. On Linux you also need `pkg-config` and `libssl-dev` (or `openssl-devel`).

### Pre-built binaries

Binaries for Linux (glibc and musl), macOS (Intel and Apple Silicon), and Windows are published to the [GitHub Releases](https://github.com/hexabyte8/catalysh/releases) page with SHA-256 checksums. Download the archive for your platform, extract the binary, and place it somewhere on your `PATH`.

### NixOS / Nix

```bash
# Run without installing
nix run github:hexabyte8/catalysh

# Install into a profile
nix profile install github:hexabyte8/catalysh

# Build a local checkout
nix build
```

See [NixOS](#nixos) for the dev-shell.

---

## First-time setup

The first time any API-backed command runs, catalysh detects the missing configuration and launches an interactive setup wizard:

```
Enter Cisco DNAC URL without a / at the end (e.g., https://dnac.example.com): https://dnac.corp.example.com
Enter your username: admin
Verify SSL certificates? (y/n): y
Store credentials on this device? (y = store encrypted on-device, n = prompt each session) [y/n]: y
Enter your password:
Credentials stored securely.
Configuration complete.
```

Settings are saved to a YAML file (see [Data storage paths](#data-storage-paths)). You can change any individual setting later with `app config` subcommands without re-running the full wizard.

---

## Usage modes

### One-liner

Pass arguments directly on the command line. catalysh runs the command and exits — ideal for scripts and automation:

```bash
catalysh show device list all
catalysh show device list hostname spine
catalysh -o json show site list | jq '.[].name'
catalysh show health network
```

### REPL

Run `catalysh` with no arguments to enter the interactive prompt. Commands have full history (up/down arrows), and the prompt shows who you are signed in as and which Catalyst Center you are using (`user@host>`, from the saved configuration):

```
$ catalysh
admin@dnac.corp.example.com> show device count
admin@dnac.corp.example.com> show client list --client-type wireless --limit 50
admin@dnac.corp.example.com> app config show
admin@dnac.corp.example.com> exit
```

History is persisted at `~/.catalysh/history` across sessions.

---

## Output formats

Every command accepts `-o <format>` (short: `-o`), which is a global flag and must come **before** the subcommand:

| Flag | Description |
|------|-------------|
| `-o table` | Human-readable table (default) |
| `-o json` | Pretty-printed JSON, suitable for `jq` |

Examples:

```bash
# Default table output
catalysh show device list all

# JSON output — pipe to jq
catalysh -o json show device list all | jq '.[] | {hostname, managementIpAddress}'

# JSON output in the REPL
admin@dnac.corp.example.com> -o json show site list
```

---

## Full command reference

### show device

| Subcommand | Description |
|---|---|
| `show device list all` | List all devices |
| `show device list hostname [<partial>]` | Filter devices by hostname substring |
| `show device list ip [<partial>]` | Filter devices by management IP |
| `show device list wlc [<partial>]` | Filter devices by associated WLC IP |
| `show device detail hostname <hostname>` | Full device detail by hostname |
| `show device detail ip <ip>` | Full device detail by IP |
| `show device detail mac <mac>` | Full device detail by MAC address |
| `show device enrichment mac <mac>` | Device enrichment by MAC address |
| `show device enrichment ip <ip>` | Device enrichment by IP address |
| `show device count` | Total device count |
| `show device health [--device-role <role>]` | Device health scores; optional role filter (`ACCESS`, `CORE`, `DISTRIBUTION`, `BORDER ROUTER`) |
| `show device compliance [--compliance-type <type>]` | Device compliance status |
| `show device stats <selector>` | Current Assurance health, CPU, memory, and reachability for a device (hostname, IP, or MAC) |
| `show device interface-stats <selector> [--problems] [--sort problems\|utilization\|name]` | Per-interface utilization, errors, and discards; `--problems` shows only ports that are down or have errors, discards, or high utilization |
| `show device trend <selector> [--hours <n>]` | Device health, CPU, and memory over time (default: 24 hours) |

### show client

| Subcommand | Description |
|---|---|
| `show client list` | List clients (default limit: 100) |
| `show client list --mac <mac>` | Filter by MAC address |
| `show client list --ipv4 <ip>` | Filter by IPv4 address |
| `show client list --ssid <ssid>` | Filter by SSID |
| `show client list --client-type wired\|wireless` | Filter by connection type |
| `show client list --site-id <id>` | Filter by site UUID |
| `show client list --limit <n> --offset <n>` | Page through results (limit 1–500, one-based offset) |
| `show client count [--minutes <n>] [--site-id <id>] [--ssid <ssid>] [--client-type wired\|wireless]` | Count matching Assurance client records without fetching the full list (default: last 60 minutes) |
| `show client count --by-type` | Report separate total, wired, and wireless counts; accepts the same time, site, and SSID filters |
| `show client detail <mac\|username>` | Full client detail by MAC address or network username |
| `show client user <username> [--exact] [--hours <n>] [--limit <n>]` | Client 360 by network username: every device the user was seen on with status, health, connected AP/switch, SSID/VLAN, site, and last seen (defaults: partial match, last 24 hours, 100 devices) |
| `show client trend <mac\|ip\|username> [--hours <n>]` | Client health, RSSI, SNR, data rate, usage, and connected AP/switch over time (default: 24 hours) |
| `show client enrichment network_user_id <user>` | Enrichment by network user ID |
| `show client enrichment mac_address <mac>` | Enrichment by MAC address |
| `show client proximity <username> [--days <n>]` | APs/locations a user has connected from (default: 14 days) |

Commands that accept a client also accept a network username (anything that is not a MAC or IPv4 address). The lookup searches clients seen in the last 24 hours with the Assurance client query API, matching partial names (so `jdoe` finds `CORP\jdoe` and `jdoe@corp.com`). It picks the exact match if there is one, preferring connected and most recently seen devices. If several different users match, it asks for a more specific name. Use `show client user <username>` to see every device the user is on.

### show site

| Subcommand | Description |
|---|---|
| `show site list` | List all sites |
| `show site health [--site-type area\|building\|floor]` | Site health scores |

### show issue

| Subcommand | Description |
|---|---|
| `show issue list` | List all issues |
| `show issue list <search-option> <value>` | Filter issues; options: `start-time`, `end-time`, `site-id`, `device-id`, `mac-address`, `priority`, `ai-driven`, `issue-status` |
| `show issue search [--status active\|resolved\|ignored] [--priority p1..p4] [--severity high\|medium\|low] [--entity network-device\|client\|application\|sensor]` | Search Assurance issues, newest first; also accepts `--client <mac\|ip>`, `--device <selector>`, `--site-id`, `--hours` (default 24), and `--limit` (default 50). Repeat or comma-separate values to match several |
| `show issue detail <issue-id>` | Issue description, affected entity, and Catalyst Center's suggested actions with the commands to run |

### issue

These commands change issue state in Catalyst Center. They list the issues first and ask for confirmation. Use `--yes` in scripts; without it, they refuse to run when stdin is not a terminal.

| Subcommand | Description |
|---|---|
| `issue resolve <issue-id>... [--yes]` | Mark one or more issues resolved |
| `issue ignore <issue-id>... [--hours <n>] [--yes]` | Ignore issues for a number of hours (default: 24) |

### show event

| Subcommand | Description |
|---|---|
| `show event list --client <mac\|ip>` | Onboarding, roaming, and disconnect events for one client |
| `show event list --device <selector>` | Events for a switch, router, or WLC; for an AP, its own events |
| `show event list --device <ap> --ap-clients` | Wireless client events seen on an AP |
| `show event list --family <families>` | Events across families (`switches`, `routers`, `wlc`, `ap`, `third-party`, `wired-client`, `wireless-client`); client, AP, and other device families cannot be mixed |
| `show event list ... [--site-id <id>] [--hours <n>] [--severity <0-6>] [--failures] [--limit <n>]` | Common filters. `--severity` keeps syslog severity at that level or worse (0 = emergency, 6 = info; network devices and wired clients only). `--failures` keeps only failed events (defaults: 24 hours, 50 events) |
| `show event detail <event-id>` | Full event detail, including the step-by-step onboarding sequence for wireless client events |

### trace

| Subcommand | Description |
|---|---|
| `trace client <mac\|ip\|username> [--hours <n>] [--events <n>]` | Collect a client troubleshooting report in one command: client state, automated findings, the connected AP or switch (and switch port counters for wired clients), active issues with suggested actions, recent events, and a signal/health summary (defaults: 4 hours, 20 events) |
| `trace client <mac\|ip\|username> --dest <ip> [--dest-port <n>] [--protocol tcp\|udp]` | Also run a path trace from the client to a destination |

Each section is collected independently, so one failed API call does not stop the rest of the report. Use `-o json` to save the full report for a ticket.

```bash
catalysh trace client 10.1.20.45 --hours 8
catalysh -o json trace client aa:bb:cc:dd:ee:ff > client-trace.json
catalysh show event list --client 10.1.20.45 --failures
catalysh show issue search --priority p1,p2 --status active
```

### show app

| Subcommand | Description |
|---|---|
| `show app list --site-id <building-id> [--ssid <ssid>] [--name <app>] [--hours <n>] [--sort <field>] [--limit <n>]` | Application experience for one building: health, usage, throughput, packet loss, latency, and jitter. Catalyst Center requires a building UUID (see `show site list`). Sort by `health` (worst first, default), `usage`, `loss`, `latency`, `jitter`, or `name` |

### show topology

| Subcommand | Description |
|---|---|
| `show topology physical` | Physical topology |
| `show topology sites` | Site topology |
| `show topology l3 <type>` | L3 topology by routing protocol (e.g., `OSPF`, `IS-IS`) |
| `show topology vlans` | VLAN names |

### show health

| Subcommand | Description |
|---|---|
| `show health network [--site-id <id>]` | Overall network health |
| `show health client [--site-id <id>]` | Client health summary |

### Terminal dashboards

| Subcommand | Description |
|---|---|
| `tui health` | View client health (good/fair/poor/idle counts for all, wired, and wireless clients), the full site hierarchy (areas, buildings, and floors) with network and client health and active issues per site, and charts of devices by health and issues by priority |
| `tui connections [--minutes <n>] [--site-id <id>] [--ssid <ssid>]` | View client counts by connection type (default: last 60 minutes) |
| `tui client <mac\|ip\|username> [--hours <n>] [--refresh <secs>]` | Live client troubleshooting with seven days of history by default (up to 100 newest events, refresh every 60 seconds). `Enter` fetches the selected event's full details, formatted as labelled sections (result, client, location, AP and radio) with wireless child events as a step-by-step timeline (failed steps in red); `a` shows every attribute. `w` changes the time range. With a username, `Tab`/`Shift-Tab` switch between devices. |
| `tui issues [--hours <n>]` | Browse every active Assurance issue (last 24 hours by default). The list reads every page of the API, so it is not capped; large lists take a few seconds to load. Press `s` to sort by most recent, priority, or site. `Enter` opens an issue's details, grouped and labelled (affected device, location, connectivity) with Cisco's suggested actions; `a` toggles the raw Catalyst Center attributes. `w` changes the time range. |
| `tui devices [--unassigned]` | Browse every network device with its site and health. Devices without a site are listed first and marked *unassigned*; `u` shows all, only unassigned, or only assigned devices, and `o` sorts by site, name, or health. `Enter` opens a device. `Space` marks devices and `a` assigns the marked (or selected) devices to a site. Devices load several pages at a time and appear as they arrive. The list and the site list are cached for 10 minutes, so reopening the view or going back from a device is instant (`r` reloads). After an assignment, the devices move to their new site in the list without a reload. |
| `tui device <device>` | Open one device by hostname, management IP, MAC, serial number, or UUID: its health, active issues, Command Runner triage, and, for APs, AP configuration. |

**Device actions.** These work in any device view, whether opened from a site's **Devices** tab in `tui health`, from an issue (`d`), or with `tui device`:

- `a` assigns the device to a building or floor with the [Assign network devices to a site API](https://developer.cisco.com/docs/catalyst-center/assign-network-devices-to-a-site/) (Catalyst Center 2.3.7.6+). Type to filter sites, `Enter` to choose, then `F8` to send. APs and sensors go on floors and other devices in buildings. Provisioned devices cannot be moved this way. The view follows the task with a progress spinner; afterwards the device list shows the new site without reloading. This also works from a site's **Devices** tab.
- `t` runs read-only `show` commands with Command Runner, like **Run Commands** in Catalyst Center. Presets depend on the device type (switch, router, wireless controller, or AP). Press `Space` to choose commands, `a` to add your own, and `Enter` to run; the output appears in the view. From an issue, `t` preselects its suggested commands. Command Runner cannot run commands on APs, so AP commands run on the AP's controller (`show ap name <ap> ...`). The commands and syntax must be allowed by Command Runner on that platform.
- `c` (APs only) shows the AP's current settings and lets you change any of them with the [Configure Access Points V2 API](https://developer.cisco.com/docs/catalyst-center/2-3-7-9/configure-access-points-v2/): hostname, admin status, AP mode, failover priority, LED status and brightness, location (or `@site`), primary/secondary/tertiary controllers, CleanAir per band, and per-radio settings for the 2.4 GHz, 5 GHz, 6 GHz, and XOR radios (admin status, role, channel, width, power, antenna, gain, cable, and cable loss; the XOR radio also has its band). Most settings are picked from a list: `←`/`→` steps through the choices, and `Space` (or typing) opens a filterable list. Controllers are the wireless controllers in inventory plus the AP's current ones; channels and widths match each radio's band. Only the hostname, location, antenna and cable names, and cable loss are typed. Settings left at *unchanged* are not sent (`Del` resets one). `Enter` reviews the exact request; nothing is sent until you press `F8`. While Catalyst Center works, a spinner shows the elapsed time, the task ID, and its progress. The view then reports whether the task completed or failed. This requires permission to configure APs.

To exercise the API contracts without a Catalyst Center instance, run `cargo test --locked`. The tests use a local mock controller to check the request formats for client history, event and issue details, Command Runner batches and output files, and AP configuration and task status. They do not authenticate to or change live infrastructure.

Press `r` to refresh a dashboard or `q` to exit. In `tui health`, press `Space` (or `→`/`←`) to expand or collapse a site, and `Enter` to open it. The site view has three tabs (`Tab`/`←`/`→` or `1`–`3`): **Health** (device health by role with healthy/total counts, wired and wireless client health, data usage, and P1–P4 issue counts), **Issues** (active issues at the site and every site below it; `s` sorts by most recent, priority, or site), and **Devices** (network devices at the site and its buildings and floors, least healthy first). Select an issue and press `Enter` for its full details, affected entity, and suggested actions. Select a device and press `Enter` for its health metrics (CPU, memory, link errors, discards, radio scores) and its own active issues, which you can open in turn. `Esc` goes back one level. Issues use the selected time range; each list shows every matching issue and up to 500 devices. Health shown is the latest available; the time range tabs (3h by default, `Tab` to switch) set the trend charts and the window for site issue counts. Site health loads on demand for the sites on screen. The site tree and per-site health use the `sites` and `siteHealthSummaries` APIs, which need Catalyst Center 2.3.7.6 or later. In `tui client`, use the arrow keys or `j`/`k` to select an event and `Enter` to show its details.

**Search.** Press `/` in `tui issues`, `tui devices`, `tui device`, `tui client` (events), `tui health` (site tree), and the drill-down issue and device lists to filter as you type. Every word must appear (case-insensitive) in the name, site, category, priority, IP, MAC, serial, or (for issues) the affected device's attributes. `Enter` keeps the filter, and `Esc` clears it.

**Time ranges.** In `tui client`, `tui health`, `tui issues`, and `tui device`, press `w` to pick the time range: a preset (3h, 24h, 7d, and in the health and issue views 30d), or a custom **From**/**To** window. Each accepts `YYYY-MM-DD HH:MM`, `YYYY-MM-DD` (as **To**, the end of that day), `HH:MM` (today), `today`, `yesterday`, `now`, or an offset such as `-2h`, `-30m`, or `-3d`. Press `Enter` to apply or `Esc` to cancel. Client events go back at most 7 days. A custom window is fixed, so the client view stops auto-refreshing. In `tui health` the window also sets the site issue counts and the issue lists in drill-down views; trend charts show at most the last 7 days of it. `show client count` and `tui connections` use the [Catalyst Center 2.3.7.7 Assurance client count API](https://developer.cisco.com/docs/catalyst-center/2-3-7-7/retrieves-the-total-count-of-clients-by-applying-basic-filtering/). The counts are clients seen during the selected time window, not live sessions. Catalyst Center returns the total separately; it is not computed by adding the wired and wireless counts.

```bash
catalysh -o json show client count --by-type --minutes 30
catalysh tui connections --ssid CorpWiFi
```

Commands that take `--hours` accept 1–168, because the Assurance APIs return at most 7 days of history. Times are shown in your local time zone. The event, issue, trend, application, and device statistics commands use the Catalyst Center 2.3.7.x [Assurance APIs](https://developer.cisco.com/docs/catalyst-center/2-3-7-7/).

### show wireless

| Subcommand | Description |
|---|---|
| `show wireless ssid --site-id <id>` | SSIDs configured for a site |

### show ap

| Subcommand | Description |
|---|---|
| `show ap config <selector>` | AP configuration by hostname, management IP, or MAC address |
| `show ap neighbors <selector>` | AP uplink switch, connected interface, status, VLAN, speed, and description |
| `show ap rf-profile` | All RF profiles |

### show tag

| Subcommand | Description |
|---|---|
| `show tag list [--name <name>]` | List tags, optionally filtered by name |
| `show tag members <tag-id>` | Members assigned to a tag |

### show path

| Subcommand | Description |
|---|---|
| `show path list` | List existing path trace flows |
| `show path trace --source-ip <ip> --dest-ip <ip>` | Start a new path trace; optional: `--source-port`, `--dest-port`, `--protocol` |
| `show path get <flow-id>` | Get path trace detail by flow analysis ID |

### show task

| Subcommand | Description |
|---|---|
| `show task list [--offset <n>] [--limit <n>]` | List tasks (default offset: 1, limit: 10) |
| `show task get <task-id>` | Task detail and status by ID |

### show eox

| Subcommand | Description |
|---|---|
| `show eox summary` | End-of-Life summary counts |
| `show eox devices [--limit <n>]` | Devices with active EoX alerts |
| `show eox device <device-id>` | EoX detail for a specific device UUID |

### show advisory

| Subcommand | Description |
|---|---|
| `show advisory list` | All security advisories |
| `show advisory device <device-id>` | Advisories affecting a specific device |
| `show advisory aggregate` | Advisory counts by severity |

### show discovery

| Subcommand | Description |
|---|---|
| `show discovery list [--limit <n>]` | List discovery jobs |
| `show discovery get <id>` | Discovery job detail by ID |

### show platform

| Subcommand | Description |
|---|---|
| `show platform release` | Catalyst Center platform release information |
| `show platform packages` | Installed platform packages |
| `show platform health [--summary] [--domain <d>] [--subdomain <s>] [--limit <n>]` | Catalyst Center appliance health events (services, disk, and other system checks) |

### show network-settings

| Subcommand | Description |
|---|---|
| `show network-settings global` | Global network settings (DNS, NTP, domain) |

### run command

Run read-only CLI commands on managed devices via the Catalyst Center command runner.

| Subcommand | Description |
|---|---|
| `run command legit-reads` | List the CLI commands permitted by the command runner |
| `run command exec --devices <uuid1,uuid2,...> --commands <cmd> [<cmd> ...]` | Execute commands on devices; returns a task ID |

The `exec` subcommand is asynchronous. Use `show task get <task-id>` to poll for output.

### config

```bash
admin@dnac.corp.example.com> config
```

Enters a sub-REPL in configuration mode for making configuration changes interactively.

### app config

| Subcommand | Description |
|---|---|
| `app config show` | Display current configuration |
| `app config reset` | Reset configuration and credentials (runs setup wizard on next API call) |
| `app config set-url <url>` | Update the Catalyst Center URL |
| `app config set-verify-ssl enable` | Enable SSL certificate verification |
| `app config set-verify-ssl disable` | Disable SSL certificate verification |
| `app config reset-credentials` | Wipe stored credentials and optionally re-enter them |
| `app config set-credential-mode store` | Store credentials encrypted on-device (default) |
| `app config set-credential-mode session` | Never persist credentials; prompt on each session |
| `app config install-cert <path>` | Install a custom CA certificate (PEM or DER) |
| `app config list-certs` | List installed custom CA certificates |
| `app config remove-cert <filename>` | Remove an installed certificate by filename |

### app update / app version

```bash
app update    # Download and replace the binary with the latest GitHub Release
app version   # Print the currently running version
```

### clear / exit

```bash
clear   # Clear the terminal screen
exit    # Exit the REPL (Ctrl-D also works)
```

---

## SSL certificates

### Why you might need a custom certificate

Catalyst Center deployments are commonly accessed with a certificate signed by a private corporate CA that is not in the system trust store. If `verify-ssl` is enabled and you see TLS errors, you have two options:

1. **Disable verification** — quick but not recommended for production:
   ```bash
   app config set-verify-ssl disable
   ```

2. **Install the CA certificate** — the correct approach:
   ```bash
   app config install-cert /path/to/your-corporate-ca.pem
   ```

catalysh stores the certificate in its own certs directory and loads it automatically on every request when `verify-ssl` is enabled. The system trust store is not modified.

### Obtaining the certificate

**From a browser (Chrome/Firefox):**
1. Navigate to the Catalyst Center URL.
2. Click the padlock → Certificate → download the root CA in PEM format.

**Using openssl:**
```bash
openssl s_client -connect dnac.corp.example.com:443 -showcerts </dev/null 2>/dev/null \
  | openssl x509 -outform PEM > dnac-ca.pem
```

### Managing certificates

```bash
# Install
app config install-cert ~/downloads/dnac-ca.pem

# Verify it was stored
app config list-certs

# Remove if no longer needed
app config remove-cert dnac-ca.pem
```

### Certificate + verify-ssl relationship

Custom certificates are only loaded when `verify-ssl` is **enabled**. If verification is disabled, certificates in the certs directory are ignored entirely.

---

## Credential storage

catalysh supports two credential modes, configured at setup or changed at any time with `app config set-credential-mode`:

| Mode | Behaviour |
|---|---|
| `store` *(default)* | Credentials are AES-GCM encrypted with a machine-bound key and stored in `credentials.db`. No password prompt after initial setup. |
| `session` | Credentials are never written to disk. You are prompted for a password whenever the cached authentication token expires. |

To switch modes:

```bash
app config set-credential-mode session   # removes credentials.db if present
app config set-credential-mode store     # prompts for password and stores it
```

---

## Data storage paths

catalysh follows OS conventions for application data:

| Platform | Base directory |
|---|---|
| Linux | `~/.config/catalysh/` |
| macOS | `~/Library/Application Support/catalysh/` |
| Windows | `%APPDATA%\catalysh\` |

Files in that directory:

| File | Contents |
|---|---|
| `config.yml` | URL, username, `verify_ssl`, `credential_mode` |
| `credentials.db` | AES-GCM encrypted credentials (store-on-device mode only) |
| `certs/` | Custom CA certificates installed via `app config install-cert` |

Command history is stored separately at `~/.catalysh/history` (10 000-line rolling buffer).

---

## NixOS

A `flake.nix` is included. Available outputs (per `flake-utils` default systems):

```bash
# Build the binary
nix build

# Run without installing
nix run

# Open a dev shell with Rust, clippy, rustfmt, cargo-watch, cargo-edit, and openssl
nix develop
```

The dev shell sets `PKG_CONFIG_PATH`, `OPENSSL_DIR`, and `OPENSSL_LIB_DIR` so `cargo build` works out of the box without extra environment setup.

---

## Troubleshooting

### Authentication errors

- **401 Unauthorized** — Wrong username or password. Run `app config reset-credentials` to re-enter them.
- **Config not found** — The wizard will run automatically; or run `app config reset` to force it.
- **Token expired mid-session** — catalysh reauthenticates transparently. If it loops, check that your Catalyst Center user account is not locked.

### SSL / TLS errors

- `certificate verify failed` — Your Catalyst Center uses a private CA. Install the cert: `app config install-cert <ca.pem>` and ensure `verify-ssl` is enabled.
- `unable to get local issuer certificate` — Same as above; you need the root CA, not the leaf certificate.
- Self-signed certificate for dev/lab — Use `app config set-verify-ssl disable` (not recommended for production).

### Connection errors

- Verify the URL has no trailing slash: `https://dnac.example.com` ✓, `https://dnac.example.com/` ✗.
- Confirm the host is reachable: `curl -k https://dnac.example.com/dna/system/api/v1/auth/token -u admin`.
- Check firewall rules — catalysh reaches Catalyst Center only on HTTPS (port 443).

---

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for the architecture overview, development setup, and step-by-step guide to adding new commands. The detailed developer reference for adding API-backed show commands is in [docs/ADDING_COMMANDS.md](docs/ADDING_COMMANDS.md).
