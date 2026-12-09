//! What hangar runs inside a bay: the guest contract in
//! docs/configuration.md. POSIX `sh` and busybox tools only, no init
//! system.

use std::time::Duration;

use crate::bay::{PILOT, ROOT, wait};
use crate::error::{Result, bail};
use crate::sandbox::Sandbox;

/// Root's only PATH: never a folder pilot can write to.
pub(crate) const ROOT_PATH: &str =
    "export PATH=/bin:/sbin:/usr/bin:/usr/sbin\n";

pub(crate) fn root_command(
    script: &str,
    name: &str,
    args: &[&str],
) -> Vec<String> {
    let mut command = vec![
        "/bin/sh".to_string(),
        "-c".into(),
        format!("{ROOT_PATH}{script}"),
        name.into(),
    ];
    command.extend(args.iter().map(|arg| (*arg).to_string()));
    command
}

pub(crate) fn exec_root(
    sandbox: &dyn Sandbox,
    vm: &str,
    command: &[String],
    stdin: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let command: Vec<&str> = command.iter().map(String::as_str).collect();
    sandbox.exec(vm, Some(ROOT), &command, stdin)
}

pub(crate) fn wait_ready(
    sandbox: &dyn Sandbox,
    vm: &str,
    timeout: Duration,
    pause: Duration,
) -> Result<()> {
    let ready = root_command("true", "hangar-ready", &[]);
    let probe = || match exec_root(sandbox, vm, &ready, None) {
        Ok(_) => Ok(()),
        Err(error) => Err(error.to_string()),
    };
    if let Err(last) = wait(timeout, pause, probe) {
        bail!("{vm} did not start: {last}");
    }
    Ok(())
}

/// `$1` is the root folder: `/` in a bay. Safe to run on every `up`.
const PREPARE: &str = r#"r=${1%/}
grep -q '^pilot:' "$r/etc/passwd" ||
  echo 'pilot:x:1000:1000:pilot:/home/pilot:/bin/sh' >>"$r/etc/passwd"
grep -q '^pilot:' "$r/etc/group" || echo 'pilot:x:1000:' >>"$r/etc/group"
mkdir -p "$r/run/user/1000" "$r/run/hangar/runs" "$r/var/lib/pilot" \
  "$r/var/lib/hangar/runs" "$r/etc/hangar" "$r/etc/profile.d"
chmod 0700 "$r/run/user/1000"
chown 1000:1000 "$r/run/user/1000" "$r/run/hangar/runs" "$r/var/lib/pilot" \
  "$r/var/lib/hangar/runs"
[ ! -e "$r/dev/net/tun" ] || chmod 0666 "$r/dev/net/tun"
cat >"$r/etc/profile.d/hangar.sh.tmp" <<'EOF'
"#;

/// `msb exec` is no login: this gives a login shell its user, the proxy
/// and bay env, and the tools of the image and of `packages`.
const PROFILE_HOOK: &str = r#": "${USER:=$(id -un)}" "${LOGNAME:=$USER}"
export USER LOGNAME XDG_RUNTIME_DIR="/run/user/$(id -u)"
for f in /etc/hangar/proxy.env /etc/hangar/bay.env; do
  if [ -r "$f" ]; then set -a; . "$f"; set +a; fi
done
if [ -z "${DOCKER_HOST:-}" ] && [ -S "$XDG_RUNTIME_DIR/docker.sock" ]; then
  export DOCKER_HOST="unix://$XDG_RUNTIME_DIR/docker.sock"
fi
for f in /opt/hangar/bin /nix/var/nix/profiles/hangar/bin; do
  if [ -d "$f" ]; then PATH="$f:$PATH"; fi
done
unset f
export PATH
"#;

const PREPARE_END: &str = r#"EOF
chmod 0644 "$r/etc/profile.d/hangar.sh.tmp"
mv -f "$r/etc/profile.d/hangar.sh.tmp" "$r/etc/profile.d/hangar.sh""#;

fn prepare_script() -> String {
    [PREPARE, PROFILE_HOOK, PREPARE_END].concat()
}

pub(crate) fn prepare(sandbox: &dyn Sandbox, vm: &str) -> Result<()> {
    let command = root_command(&prepare_script(), "hangar-prepare", &["/"]);
    exec_root(sandbox, vm, &command, None).map(drop)
}

/// The image's CA bundle, wherever its distribution keeps it, then the
/// proxy's CA from stdin.
pub(crate) const CA_FILL: &str = r#"{ for ca in /etc/ssl/certs/ca-certificates.crt \
    /etc/ssl/certs/ca-bundle.crt /etc/pki/tls/certs/ca-bundle.crt; do
    if [ -f "$ca" ]; then cat "$ca" && break; fi
  done
  [ -f "$ca" ] || { echo "no system CA bundle" >&2; exit 1; }
  cat -; }"#;

/// A run's pidfile and the state it started with; tmpfs, so a restarted
/// VM starts every run again.
pub(crate) const RUNS: &str = "/run/hangar/runs";
/// On the VM's disk: a run's log outlives a restart.
pub(crate) const RUN_LOGS: &str = "/var/lib/hangar/runs";

pub(crate) fn run_log(name: &str) -> String {
    format!("{RUN_LOGS}/{name}.log")
}

/// `$1` is the runs folder, `$2` a run's name. A run is its own session
/// and process group. Its pidfile holds its PID and start time: an `exec`
/// keeps both, a reused PID has another start time. A zombie counts as
/// gone: PID 1 may never reap it.
const RUN_COMMON: &str = r#"since() {
  stat=$(cat "/proc/$1/stat" 2>/dev/null) || return 1
  set -- ${stat##*) }
  [ "$1" != Z ] && echo "${20}"
}
group_alive() {
  group=$1
  for f in /proc/[0-9]*/stat; do
    stat=$(cat "$f" 2>/dev/null) || continue
    set -- ${stat##*) }
    [ "$3" != "$group" ] || [ "$1" = Z ] || return 0
  done
  return 1
}
alive() {
  read -r pid recorded <"$1/$2.pid" 2>/dev/null &&
    now=$(since "$pid") && [ "$now" = "$recorded" ]
}
stop() {
  if alive "$1" "$2"; then
    kill -TERM "-$pid" 2>/dev/null
    i=0
    while group_alive "$pid" && [ "$i" -lt 10 ]; do
      sleep 1
      i=$((i + 1))
    done
    kill -KILL "-$pid" 2>/dev/null
  fi
  rm -f "$1/$2.pid" "$1/$2.want"
}
"#;

/// Starts run `$2` with the command `$3` unless it already runs with the
/// marker `$4` and the proxy env (`$5`) and CA (`$6`) it has now; prints
/// `running`, `started` or `restarted`. The checksum is taken in the
/// guest, so nothing derived from the login reaches the host. Logs go to
/// `$7`, kept to about 10 MiB.
const START_RUN: &str = r#"want="$4 $(cat "$5" "$6" | cksum)"
again=
if alive "$1" "$2"; then
  [ "$(cat "$1/$2.want")" != "$want" ] || exec echo running
  stop "$1" "$2"
  again=re
fi
log="$7/$2.log"
if [ -f "$log" ] && [ "$(wc -c <"$log")" -gt 10485760 ]; then
  mv -f "$log" "$log.1"
fi
setsid sh -lc "$3" </dev/null >>"$log" 2>&1 &
echo "$! $(since "$!")" >"$1/$2.pid"
echo "$want" >"$1/$2.want"
echo "${again}started""#;

const STOP_RUN: &str = r#"stop "$1" "$2""#;

/// One line per run: its name, then `active` or `exited`.
const LIST_RUNS: &str = r#"for f in "$1"/*.pid; do
  [ -f "$f" ] || continue
  name=${f##*/}
  name=${name%.pid}
  if alive "$1" "$name"; then echo "$name active"; else echo "$name exited"; fi
done"#;

fn run_script(script: &str) -> String {
    [RUN_COMMON, script].concat()
}

fn pilot(
    sandbox: &dyn Sandbox,
    vm: &str,
    script: &str,
    name: &str,
    args: &[&str],
) -> Result<String> {
    let script = run_script(script);
    let mut command = vec!["sh", "-c", &script, name];
    command.extend(args);
    let output = sandbox.exec(vm, Some(PILOT), &command, None)?;
    Ok(String::from_utf8_lossy(&output).trim().to_string())
}

pub(crate) struct Run<'a> {
    pub(crate) name: &'a str,
    pub(crate) command: &'a str,
    pub(crate) marker: &'a str,
}

/// Prints what `START_RUN` did: `running`, `started` or `restarted`.
pub(crate) fn start_run(
    sandbox: &dyn Sandbox,
    vm: &str,
    run: &Run,
    proxy_env: &str,
    ca: &str,
) -> Result<String> {
    let args = [
        RUNS,
        run.name,
        run.command,
        run.marker,
        proxy_env,
        ca,
        RUN_LOGS,
    ];
    pilot(sandbox, vm, START_RUN, "hangar-run", &args)
}

pub(crate) fn stop_run(
    sandbox: &dyn Sandbox,
    vm: &str,
    name: &str,
) -> Result<()> {
    pilot(sandbox, vm, STOP_RUN, "hangar-run-stop", &[RUNS, name]).map(drop)
}

/// Each run hangar started in `vm`, and whether it still runs.
pub(crate) fn run_states(
    sandbox: &dyn Sandbox,
    vm: &str,
) -> Result<Vec<(String, bool)>> {
    let listed = pilot(sandbox, vm, LIST_RUNS, "hangar-runs", &[RUNS])?;
    Ok(listed
        .lines()
        .filter_map(|line| {
            let (name, state) = line.split_once(' ')?;
            Some((name.to_string(), state == "active"))
        })
        .collect())
}

/// Rootless Docker, a run hangar keeps beside the apps' when the image
/// has Docker; its data lives on the bay's disk, where overlays work.
pub(crate) const DOCKERD_RUN: &str = "dockerd";
pub(crate) const DOCKERD: &str =
    "exec dockerd-rootless --data-root /var/lib/pilot/docker";

/// What an image can do beyond the guest contract, from its label or a
/// bay's `imageFeatures`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Features {
    pub(crate) packages: bool,
    pub(crate) docker: bool,
}

pub(crate) const FEATURES_LABEL: &str = "dev.hangar.features";

impl Features {
    pub(crate) fn parse(label: &str) -> Result<Self> {
        Self::from_words(
            label.split(',').map(str::trim).filter(|w| !w.is_empty()),
        )
    }

    pub(crate) fn from_words<'a>(
        words: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self> {
        let mut features = Self::default();
        for word in words {
            match word {
                "packages" => features.packages = true,
                "docker" => features.docker = true,
                other => {
                    bail!(
                        "unknown image feature {other:?}: known are packages, docker"
                    )
                }
            }
        }
        Ok(features)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CA_FILL, Features, PROFILE_HOOK, ROOT_PATH, prepare_script,
        root_command, wait_ready,
    };
    use crate::sandbox::fake::FakeSandbox;
    use crate::testing::scratch_dir;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::{Command, Output};
    use std::time::Duration;

    fn sh(script: &str, args: &[&str], path: Option<&Path>) -> Output {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script, "test"]).args(args);
        if let Some(path) = path {
            let host = std::env::var("PATH").unwrap();
            command.env("PATH", format!("{}:{host}", path.display()));
        }
        command.output().unwrap()
    }

    /// Root files and `chown` to uid 1000 need root: the host test has
    /// neither, so `chown` is a stub.
    fn guest_root(name: &str) -> std::path::PathBuf {
        let root = scratch_dir(name);
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::write(root.join("etc/passwd"), "root:x:0:0:root:/root:/bin/sh\n")
            .unwrap();
        fs::write(root.join("etc/group"), "root:x:0:\n").unwrap();
        let bin = root.join("stub");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("chown"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(
            bin.join("chown"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        root
    }

    fn prepare_in(root: &Path) {
        let script = prepare_script();
        let output =
            sh(&script, &[root.to_str().unwrap()], Some(&root.join("stub")));
        assert!(output.status.success(), "{output:?}");
    }

    #[test]
    fn prepare_adds_pilot_once() {
        let root = guest_root("guest-prepare");
        prepare_in(&root);
        prepare_in(&root);
        let passwd = fs::read_to_string(root.join("etc/passwd")).unwrap();
        let pilots = passwd.lines().filter(|line| line.starts_with("pilot:"));
        assert_eq!(pilots.count(), 1, "{passwd}");
        let group = fs::read_to_string(root.join("etc/group")).unwrap();
        assert_eq!(group, "root:x:0:\npilot:x:1000:\n");
        for folder in ["run/hangar/runs", "var/lib/hangar/runs", "etc/hangar"] {
            assert!(root.join(folder).is_dir(), "{folder}");
        }
        let hook = root.join("etc/profile.d/hangar.sh");
        assert_eq!(fs::read_to_string(&hook).unwrap(), PROFILE_HOOK);
        let mode = fs::metadata(&hook).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
        let user = fs::metadata(root.join("run/user/1000")).unwrap();
        assert_eq!(user.permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn prepare_keeps_an_existing_pilot() {
        let root = guest_root("guest-prepare-pilot");
        let passwd = "root:x:0:0:root:/root:/bin/sh\n\
                      pilot:x:1000:1000::/home/pilot:/bin/ash\n";
        fs::write(root.join("etc/passwd"), passwd).unwrap();
        prepare_in(&root);
        assert_eq!(
            fs::read_to_string(root.join("etc/passwd")).unwrap(),
            passwd
        );
    }

    #[test]
    fn the_profile_hook_loads_both_env_files() {
        let dir = scratch_dir("guest-profile");
        fs::write(dir.join("proxy.env"), "HTTPS_PROXY='http://p:1'\n").unwrap();
        fs::write(dir.join("bay.env"), "TEAM='a b'\n").unwrap();
        let hook = PROFILE_HOOK
            .replace("/etc/hangar/", &format!("{}/", dir.display()));
        let script = format!("{hook}\necho \"$HTTPS_PROXY|$TEAM|$USER\"");
        let output = sh(&script, &[], None);
        assert!(output.status.success(), "{output:?}");
        let user = String::from_utf8(
            Command::new("id").arg("-un").output().unwrap().stdout,
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("http://p:1|a b|{user}")
        );
    }

    fn fill_with(dir: &Path) -> String {
        CA_FILL.replace("/etc/", &format!("{}/etc/", dir.display()))
    }

    #[test]
    fn system_ca_takes_the_first_bundle_found() {
        let dir = scratch_dir("guest-ca");
        fs::create_dir_all(dir.join("etc/ssl/certs")).unwrap();
        fs::create_dir_all(dir.join("etc/pki/tls/certs")).unwrap();
        fs::write(dir.join("etc/ssl/certs/ca-bundle.crt"), "SYSTEM\n").unwrap();
        fs::write(dir.join("etc/pki/tls/certs/ca-bundle.crt"), "LATER\n")
            .unwrap();
        let output = Command::new("/bin/sh")
            .args(["-c", &fill_with(&dir)])
            .stdin(
                fs::File::open(dir.join("etc/pki/tls/certs/ca-bundle.crt"))
                    .unwrap(),
            )
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            "SYSTEM\nLATER\n"
        );
    }

    #[test]
    fn system_ca_fails_without_one() {
        let dir = scratch_dir("guest-no-ca");
        let output = sh(&fill_with(&dir), &[], None);
        assert!(!output.status.success());
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            "no system CA bundle\n"
        );
    }

    #[test]
    fn features_parse_the_label() {
        let both = Features {
            packages: true,
            docker: true,
        };
        assert_eq!(Features::parse("packages,docker").unwrap(), both);
        assert_eq!(Features::parse("").unwrap(), Features::default());
        let docker = Features {
            packages: false,
            docker: true,
        };
        assert_eq!(Features::parse(" docker ").unwrap(), docker);
    }

    #[test]
    fn features_refuse_an_unknown_word() {
        assert_eq!(
            Features::parse("docker,gpu").unwrap_err().to_string(),
            r#"unknown image feature "gpu": known are packages, docker"#
        );
    }

    #[test]
    fn no_code_reaches_for_systemd_or_nixos() {
        let banned = [
            ["system", "ctl"].concat(),
            ["systemd", "-run"].concat(),
            ["journal", "ctl"].concat(),
            ["/run/current", "-system"].concat(),
        ];
        let mut sources = vec![Path::new("src").to_path_buf()];
        let mut hits = Vec::new();
        while let Some(path) = sources.pop() {
            if path.is_dir() {
                sources.extend(
                    fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()),
                );
                continue;
            }
            let text = fs::read_to_string(&path).unwrap_or_default();
            for word in &banned {
                if text.contains(word.as_str()) {
                    hits.push(format!("{}: {word}", path.display()));
                }
            }
        }
        assert!(hits.is_empty(), "{hits:#?}");
    }

    #[test]
    fn every_root_command_fixes_path() {
        let command = root_command("x", "n", &["a"]);
        assert_eq!(command[..2], ["/bin/sh", "-c"]);
        assert_eq!(command[2], format!("{ROOT_PATH}x"));
        assert_eq!(command[3..], ["n", "a"]);
    }

    #[test]
    fn wait_ready_retries_until_exec_works() {
        let sandbox = FakeSandbox::default();
        sandbox.reply_once("hangar-ready", None);
        wait_ready(&sandbox, "vm", Duration::from_secs(5), Duration::ZERO)
            .unwrap();
        assert_eq!(sandbox.changes().len(), 2);
        sandbox.reply("hangar-ready", "");
        sandbox.reply_once("hangar-ready", None);
        let error = wait_ready(&sandbox, "vm", Duration::ZERO, Duration::ZERO)
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("vm did not start: exec root@vm "),
            "{error}"
        );
    }
}

#[cfg(all(test, target_os = "linux"))]
mod run_tests {
    use super::{LIST_RUNS, START_RUN, STOP_RUN, run_script};
    use crate::testing::scratch_dir;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;

    const PAUSE: Duration = Duration::from_millis(100);

    struct Guest {
        dir: PathBuf,
    }

    impl Guest {
        fn new(name: &str) -> Self {
            let dir = scratch_dir(name);
            fs::create_dir_all(dir.join("runs")).unwrap();
            fs::create_dir_all(dir.join("logs")).unwrap();
            fs::write(dir.join("proxy.env"), "login-1").unwrap();
            fs::write(dir.join("ca.crt"), "ca-1").unwrap();
            Self { dir }
        }

        fn runs(&self) -> PathBuf {
            self.dir.join("runs")
        }

        fn sh(&self, script: &str, args: &[&Path]) -> String {
            let output = Command::new("/bin/sh")
                .args(["-c", &run_script(script), "test"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        }

        fn start(&self, name: &str, command: &str) -> String {
            let dir = &self.dir;
            self.sh(
                START_RUN,
                &[
                    &self.runs(),
                    Path::new(name),
                    Path::new(command),
                    Path::new("hangar run x 1"),
                    &dir.join("proxy.env"),
                    &dir.join("ca.crt"),
                    &dir.join("logs"),
                ],
            )
        }

        fn stop(&self, name: &str) {
            self.sh(STOP_RUN, &[&self.runs(), Path::new(name)]);
        }

        fn list(&self) -> String {
            self.sh(LIST_RUNS, &[&self.runs()])
        }

        fn pid(&self, name: &str) -> i32 {
            let pid =
                fs::read_to_string(self.runs().join(format!("{name}.pid")));
            pid.unwrap().split(' ').next().unwrap().parse().unwrap()
        }
    }

    impl Drop for Guest {
        fn drop(&mut self) {
            for entry in fs::read_dir(self.runs()).unwrap().flatten() {
                let text = fs::read_to_string(entry.path()).unwrap_or_default();
                let pid = text.split(' ').next().unwrap_or_default();
                if let Ok(pid) = pid.parse::<i32>() {
                    signal_group("KILL", pid);
                }
            }
        }
    }

    fn signal_group(signal: &str, pid: i32) -> bool {
        Command::new("/bin/sh")
            .args(["-c", r#"kill "-$1" "-$2" 2>/dev/null"#, "sh", signal])
            .arg(pid.to_string())
            .status()
            .unwrap()
            .success()
    }

    fn group_alive(pid: i32) -> bool {
        let script = run_script(r#"group_alive "$1""#);
        Command::new("/bin/sh")
            .args(["-c", &script, "sh", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    }

    #[test]
    fn a_run_starts_once_and_restarts_when_the_env_or_ca_change() {
        let guest = Guest::new("guest-run-restart");
        assert_eq!(guest.start("web", "sleep 30"), "started");
        assert_eq!(guest.start("web", "sleep 30"), "running");
        fs::write(guest.dir.join("proxy.env"), "login-2").unwrap();
        assert_eq!(guest.start("web", "sleep 30"), "restarted");
        assert_eq!(guest.start("web", "sleep 30"), "running");
        fs::write(guest.dir.join("ca.crt"), "ca-2").unwrap();
        assert_eq!(guest.start("web", "sleep 30"), "restarted");
        let want = fs::read_to_string(guest.runs().join("web.want")).unwrap();
        assert!(want.starts_with("hangar run x 1 "), "{want}");
        assert!(!want.contains("login"), "{want}");
    }

    #[test]
    fn a_run_that_execs_is_still_recognised() {
        let guest = Guest::new("guest-run-exec");
        assert_eq!(guest.start("web", "exec sleep 30"), "started");
        assert_eq!(guest.start("web", "exec sleep 30"), "running");
        assert_eq!(guest.list(), "web active");
    }

    #[test]
    fn stop_run_ends_the_whole_process_group() {
        let guest = Guest::new("guest-run-stop");
        guest.start("web", "sleep 30 & sleep 30");
        let pid = guest.pid("web");
        assert!(group_alive(pid));
        guest.stop("web");
        let gone = crate::bay::wait(Duration::from_secs(2), PAUSE, || {
            if group_alive(pid) {
                Err(String::new())
            } else {
                Ok(())
            }
        });
        assert!(gone.is_ok(), "the run's group outlived its stop");
        assert_eq!(guest.list(), "");
        guest.stop("web");
    }

    #[test]
    fn run_state_ignores_a_reused_pid() {
        let guest = Guest::new("guest-run-reused");
        let mut stranger = Command::new("sleep").arg("30").spawn().unwrap();
        fs::write(guest.runs().join("web.pid"), stranger.id().to_string())
            .unwrap();
        assert_eq!(guest.list(), "web exited");
        assert_eq!(guest.start("web", "sleep 30"), "started");
        assert!(
            stranger.try_wait().unwrap().is_none(),
            "a stranger was killed"
        );
        stranger.kill().unwrap();
        stranger.wait().unwrap();
    }

    #[test]
    fn list_runs_reports_each_run() {
        let guest = Guest::new("guest-run-list");
        guest.start("a", "sleep 30");
        guest.start("b", "true");
        std::thread::sleep(PAUSE * 3);
        assert_eq!(guest.list(), "a active\nb exited");
        let log = fs::read_to_string(guest.dir.join("logs/b.log"));
        assert!(log.is_ok());
    }
}
