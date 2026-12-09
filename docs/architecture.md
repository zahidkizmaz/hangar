# Architecture

## VMs and request flow

Every VM runs on the sandbox backend, msb (microsandbox) by default:

- `hangar-bay-<name>`, a bay, where agents run. With a proxy, its only
  outbound path is that proxy's port on the host's loopback (bay →
  `host:<port>` → proxy → upstream), or the IP and port of a proxy on
  another machine. With `"proxy": null` it has the open
  internet.
- `hangar-proxy-<name>`, a managed proxy (kinds with `"run": "managed"`).
  Its own egress is the open internet; it publishes its port on the
  host's `127.0.0.1` only.

External proxies (`"url"`) run outside hangar; hangar only checks that
they answer.

## Proxies: the trait and the registry

`src/proxy/mod.rs` holds the `Proxy` and `Managed` traits and
`proxy::kinds()`, the registry: one `(name, build)` line per kind. A kind
is one file, `src/proxy/<kind>.rs`; nothing else in `src/` names one
(`no_core_module_names_a_kind`). `config.rs` checks each entry's `kind`
and location; `Hangar::load` calls the kind's `build` with a `Spec` (the
entry's fields, its location, the user's home, the proxy's data folder
and its `Secrets`), so a kind checks its own keys when the config loads.

The core never trusts a kind with the security-critical parts:

| Invariant | Enforcement |
| --- | --- |
| one egress per bay | a bay with a proxy is created with `Egress::HostPort(proxy.egress())`; direct bays and managed proxies get `Egress::Open`, a managed proxy with an upstream on this machine `Egress::OpenAndHostPort(port)` |
| egress fixed at create | the VM record holds the egress; a different one recreates the VM |
| managed proxies in their own VM | `proxy::managed` creates `hangar-proxy-<name>` from `Managed::vm()`; its mounts must resolve under the proxy's data folder |
| the CA a bay trusts | `proxy::access` checks it is exactly one PEM certificate (`ca::verify`), pinned when the kind sets `sha256` |
| secrets off argv, env and logs | logins and URLs are `Secret`s; tokens go on `exec` stdin; `VmSpec.env` is non-secret |
| proxy tokens off disk | `keychain` keeps them in the OS keychain (tool by absolute path, token on its stdin); `proxy::Secrets` reads them when needed |
| remote proxies | `proxy::external_egress` takes a `url` on another machine only with `"unsafe": true`; the bay reaches its IP only |

Kinds and how to add one: [proxy-kinds.md](proxy-kinds.md).

## The egress spec

`VmSpec.egress` is backend-neutral: `Egress::Open`,
`Egress::HostPort(port)`, one port on the host and nothing else, or
`Egress::OpenAndHostPort(port)`, both. The msb backend turns `HostPort`
into `--no-net --net-rule allow@host:tcp:<port>`, plus an ingress rule
per published port, and `OpenAndHostPort` into `allow@public` and that
host rule. The record stores it as `open`, `host:<port>` or
`open+host:<port>`.

## `hangar up`

`commands::up` selects the named bays and proxies (none: all) and what
they need: a bay's proxy, and a managed proxy's upstream bay (the one
publishing the host port of its `OpenAndHostPort` egress). It brings
each up once, after what it needs; two that need each other are an
error. A proxy's own tokens are asked for just before it starts, its
bays' tokens just before the first of them. Whatever needs a failed one
is left alone. Every resource ends in one `Change`:
`created`, `recreated` (with reasons), `updated` (with what changed),
`unchanged` or `failed`.

### A VM's plan

`lifecycle::plan` compares the VM's state and its record
(`bays/<name>/vm`, `proxies/<name>/vm`) with the wanted record: image,
egress, mounts, ports, resources and, for a managed proxy, a fingerprint.

- missing → create;
- exists without a record → recreate (`no record`);
- any field differs → recreate, with the fields as reasons;
- stopped → start; running → keep.

A recreate stops the VM first (removing is a hard kill), removes it and
creates it again. The home, the package cache and the bay's data volume
outlive it; a changed `disk` also replaces the data volume. A VM whose
create failed has no record, so the next `up` recreates it.

### A managed proxy

`proxy::managed::up`: plan and create the VM (`Managed::vm()`; the record
holds `Managed::fingerprint()`, e.g. a hash of the proxy token, and a new
one recreates the VM with empty mounts), and if the proxy doesn't answer
yet (`health`), wait until exec works, run
`Managed::start` and wait up to 60 seconds for it to come up. An external
proxy is only health-checked.

### A bay

`bay::reconcile`, each step named in its errors (`bay work: packages: …`):

1. **image**: the image's features, from its `dev.hangar.features`
   label or the bay's `imageFeatures`; a bay needing `packages` on an
   image without nix fails here, before anything is created.
2. **vm**: resolve and check the mounts (see [Mounts](#mounts)), then
   plan. A new VM gets its image (loaded first through `imageLoader`
   when set), the data volume `hangar-bay-<name>-data` at
   `/var/lib/pilot`, a tmpfs `/run`, the egress and the published ports.
3. **boot**: wait up to 2 minutes until root can exec in the VM.
4. **prepare**: as root, add `pilot` to `/etc/passwd` and `/etc/group`
   if missing, create hangar's folders, and write
   `/etc/profile.d/hangar.sh` (`src/guest.rs`). Every `up` runs it.
5. **proxy env**: `proxy::access` gets the CA, the egress and the login.
   As root over stdin, `up` writes the CA bundle
   (`/var/lib/hangar/ca-bundle.crt`: the image's CAs plus the proxy's),
   then `/etc/hangar/proxy.env` (root:pilot 0640: the proxy URL with the
   login, `NO_PROXY`, the CA variables, and the CA's SHA-256 in a header,
   so a new CA alone changes it too). Each replaces the old file only
   when it changed.
6. **docker** (with the `docker` feature): start the `dockerd` run, as
   apps start below, and wait for it to answer.
7. **packages** (with the `packages` feature): reconcile hangar's nix
   profile (below).
8. **copies**: the `copy` mounts (`src/files.rs`).
9. **env**: `/etc/hangar/bay.env`, the bay's `env`.
10. **setup checks**: each app's setup `check`; an app that fails it is
    skipped in the next step.
11. **apps**: start each run entry as pilot with `setsid sh -lc`, its own
    session, logging to `/var/lib/hangar/runs/<name>.log`. Its pidfile in
    `/run/hangar/runs` holds its PID and start time, so a reused PID never
    counts as the run. Next to it, a hash of the command, `bay.env`, the
    copies record, the proxy env and the CA bundle: an entry whose inputs
    changed restarts. Runs no app lists are stopped, their whole process
    group.

`down` stops bays, then proxies. `restart` is `down`, then `up`. `rm`
stops and removes the VM; with `--data` it also deletes the bay's folder
and data volume, or the proxy's folder and its keychain tokens.

### Package reconcile

hangar records which element of its profile
(`/nix/var/nix/profiles/hangar`) each installable became, in a record on
the VM disk. Each `up` removes recorded elements no longer listed and
installs missing ones (`nix profile add`, with `NIXPKGS_ALLOW_UNFREE=1`
for that step only); elements it didn't install are never touched. The
package cache at `/var/cache/hangar` is an extra substituter of lower
priority; cached paths still need a trusted signature. After an install,
the profile's closure is copied into the cache; a failed copy only warns.

## Mounts

`mounts::resolve` checks each `ro`/`rw` mount before anything is created:
the source resolved (symlinks followed) and as written, against your
home, the data and cache dirs (only the bay's own folders allowed), the
credentials names, and for writable mounts your home's dot directories
and `~/Library`. A missing source is created 0700 after its would-be path
passes. hangar adds its own: the home at `/home/pilot` and the package
cache at `/var/cache/hangar`, both writable. Pilot (uid 1000) owns every
mount but the cache, which is root's.

`copy` mounts go through `files::copy`: the whole set is planned first
(every symlink followed and each resolved target checked, the secret scan,
1 MiB per file, 10 MiB and 1000 entries in total), then files whose entry
is gone are removed and changed ones written atomically, contents on
stdin. `bays/<name>/copies` records a hash per file; a new VM clears it.

## State

Every path comes from `src/dirs.rs`, per the XDG Base Directory spec.

- `$XDG_DATA_HOME/hangar` (0700):
  - `bays/<name>/`: `vm` (the VM record: `image`, `egress`, `resources`,
    `port` and `mount` lines), `copies` and `home/`;
  - `proxies/<name>/`: `vm` (with the `fingerprint`) and `data/`, the
    kind's own files.
- `$XDG_CACHE_HOME/hangar/bays/<name>`: the bay's package cache. The data
  and cache dirs must not overlap: the mount rules exempt a bay's own
  folder in one and refuse everything else in both.
- `$XDG_STATE_HOME/hangar`: `hangar.log` (0600, opened without following
  symlinks) and `lock`, held by every command that changes state.
- `Hangar::leftovers`: folders in `bays/` or `proxies/` with no config
  entry. The sandbox can't list VMs, so this is how they're found.
- VM disks: a bay's root disk holds `/nix`, hangar's profile and its
  record. They are lost with the VM, so a new VM reinstalls cleanly. The
  data volume (`/var/lib/pilot`, Docker's storage) is ext4 of its own,
  because overlayfs can't stack on the image's layers.

## Who runs what in a bay

Apps never run as root. Every bay `exec` names its user.

- root: the boot prep, the CA bundle, the proxy env, the env file and
  hangar's package record.
- `pilot` (uid 1000, home `/home/pilot`): runs (apps and `dockerd`),
  setup and its check, copies, nix, `exec`, `logs` and `setup`. Docker is
  rootless and nix is single-user, both pilot's. No sudo.

Root never follows, sources or executes a path pilot can write: mount and
copy targets are in `~`, and root's execs set
`PATH=/bin:/sbin:/usr/bin:/usr/sbin`, name `/bin/sh` and never start a
login shell. In hangar's images those folders hold root-owned real files
only; pilot's tools are in `/opt/hangar` and `/nix`.

## The bay image

`nix/bay/base.nix` builds the base image (`dockerTools.buildLayeredImage`,
one layer, no `/nix`): static busybox in `/bin` as real files, the CA
bundle, root in `/etc/passwd`, and an `/etc/profile` that sources
`/etc/profile.d/*.sh`. `nix/bay/dev.nix` builds the dev image on it
(`streamLayeredImage`, with the Nix DB): a `buildEnv` of the tools linked
at `/opt/hangar`, `nix.conf` for single-user nix, `/etc/gitconfig`,
`/etc/subuid` and `/etc/subgid`, and static setuid `newuidmap` and
`newgidmap` in `/usr/bin`. `/nix` is pilot's; the store paths in the image
stay root's.

- Boot (msb): `msb create --tmpfs /run`, no init: msb's agentd is PID 1.
  It sets up the VM (mounts, network, `/etc/hosts`, `resolv.conf`) and
  appends to `/etc/profile` and the CA bundle. `/run` starts empty, so a
  restarted VM has no stale pidfile; `up` starts every run again.
- Shells: a sandbox exec is no PAM login. `/etc/profile.d/hangar.sh` sets
  `USER`, `LOGNAME` and `XDG_RUNTIME_DIR`, sources `proxy.env` and
  `bay.env` with `set -a`, and puts `/opt/hangar/bin` and hangar's
  profile first on `PATH`.
- Known gap: with `sandbox = false`, pilot's nix builds run unsandboxed.

## Config

`hangar.json` is the only config (lookup in
[configuration.md](configuration.md)). `config::resolve` checks the top
level (`proxies`, `defaults`, `bays`, `apps`, `sandbox`), merges it over
`config/defaults.json` (whose `bay` goes under each bay), checks each
proxy's kind and location and each bay's keys, picks each bay's proxy
(its own, `null`, or `defaults.proxy`; none is an error), and applies the
bay's apps (`apps::apply`). `Hangar::load` then builds the proxies and
refuses two things publishing one host port. No code outside
`config/apps/` knows an app by name.

## Files

- `src/main.rs`: argument parsing (clap) and dispatch.
- `src/commands.rs`: what each command does.
- `src/hangar.rs`: `Hangar`, the shared context (settings, data dir,
  cache root, sandbox, proxies); picks the sandbox backend.
- `src/config.rs`: lookup, merge, validation.
- `src/apps.rs`: app definitions and their merge into a bay.
- `src/proxy/mod.rs`: the traits, the registry, `access`;
  `src/proxy/managed.rs` runs a managed proxy's VM; `src/proxy/ca.rs`
  loads and checks CAs; one file per kind; `src/proxy/fake.rs` for tests.
- `src/bay.rs`: a bay's steps.
- `src/lifecycle.rs`: plans, outcomes and changes.
- `src/status.rs`: what `ps` and `inspect` report, and `ps`'s events.
- `src/output.rs`: renders results as text or `--json` and picks the exit
  code ([cli.md](cli.md)).
- `src/packages.rs`, `src/files.rs`, `src/mounts.rs`: packages, copies
  and mounts.
- `src/sandbox/mod.rs`: the `Sandbox` trait and `VmSpec`;
  `src/sandbox/msb.rs` the msb backend, `src/sandbox/fake.rs` the test
  double ([sandbox-backends.md](sandbox-backends.md)).
- `src/vm_record.rs`, `src/state.rs`, `src/dirs.rs`, `src/lock.rs`,
  `src/logger.rs`: records, the data dir layout, XDG paths, the lock and
  the log.
- `src/secret.rs`: `Secret` (redacting `Debug`, no `Display`) and the
  secret scan `env` and copies share.
- `src/keychain.rs`: the OS keychain (`security`, `secret-tool`);
  `src/proxy/secrets.rs`: a proxy's tokens, from it or a command;
  `src/prompt.rs`: asking for a token or a confirmation.
- `src/http.rs`, `src/process.rs`, `src/json.rs`, `src/error.rs`: helpers.
- `config/defaults.json`, `config/apps/*.json`: the only copy of the
  defaults and the built-in apps.
- `nix/bay/base.nix`, `nix/bay/dev.nix`: the bay images.
- `src/guest.rs`: what hangar runs in a bay: the root `PATH`, the boot
  prep, the CA lookup, runs and image features.
- `nix/module.nix`, `nix/nixos.nix`, `nix/darwin.nix`: the modules;
  `nix/cli.nix` builds the binary, `nix/microsandbox.nix` packages msb.
- `tests/cli.rs`: integration tests; `nix/tests/module.nix` renders the
  module and diffs it against `tests/module.json`, which a unit test in
  `src/config.rs` also loads.
