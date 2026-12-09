//! `packages`: hangar's own nix profile in a bay, kept in line with the
//! config. Only what hangar installed is ever removed, and the package
//! cache is never trusted without upstream signatures.

use std::collections::{BTreeMap, BTreeSet};

use crate::bay::{PILOT, PROFILE, PROXY_ENV_FILE, VM_CACHE, VM_STATE};
use crate::error::{Context, Result};
use crate::sandbox::Sandbox;
use crate::{guest, json};
use log::{info, warn};

fn tracked_path() -> String {
    format!("{VM_STATE}/packages.json")
}

const READ_TRACKED: &str = r#"cat "$1" 2>/dev/null || echo '{}'"#;
const SAVE_TRACKED: &str = r#"mkdir -p "${1%/*}" && cat >"$1""#;

/// Single-user nix, pilot's: from the image, never from `packages`.
const NIX_PATH: &str = "export PATH=/opt/hangar/bin:/nix/var/nix/profiles/default/bin:/bin:/usr/bin\n";
const LIST: &str = r#"[ -e "$1" ] || { echo '{"elements":{}}'; exit; }
exec nix profile list --json --profile "$1""#;
const REMOVE: &str = r#"profile=$1
shift
exec nix profile remove --profile "$profile" "$@""#;
const FILL_CACHE: &str = r#"exec nix copy --to "$1" "$(readlink -f "$2")""#;

type Tracked = BTreeMap<String, String>;

#[derive(Debug, PartialEq)]
struct Plan {
    remove: Vec<String>,
    install: Vec<String>,
    keep: Tracked,
}

#[derive(Clone, Copy)]
struct Vm<'a> {
    sandbox: &'a dyn Sandbox,
    name: &'a str,
}

pub(crate) fn reconcile(
    sandbox: &dyn Sandbox,
    vm: &str,
    desired: &[String],
    cache: bool,
) -> Result<Vec<String>> {
    let vm = Vm { sandbox, name: vm };
    let record = tracked_path();
    let read = guest::root_command(READ_TRACKED, "hangar-packages", &[&record]);
    let tracked = guest::exec_root(vm.sandbox, vm.name, &read, None)?;
    let tracked: Tracked = json::from_str(&String::from_utf8_lossy(&tracked))
        .context(format!("{}:{record}", vm.name))?;
    let plan = plan(desired, &tracked, &profile(vm)?);
    if !plan.remove.is_empty() {
        info!("removing {}", plan.remove.join(" "));
        let mut remove = vec![PROFILE];
        remove.extend(plan.remove.iter().map(String::as_str));
        nix(vm, REMOVE, "hangar-remove", &remove)?;
    }
    let removed = plan.remove.iter().map(|element| format!("-{element}"));
    let removed: Vec<String> = removed.collect();
    let added = apply(
        plan,
        |installable| install(vm, installable, cache),
        |tracked| save(vm, tracked),
    )?;
    if cache && !added.is_empty() {
        fill_cache(vm);
    }
    let added = added.into_iter().map(|element| format!("+{element}"));
    Ok(added.chain(removed).collect())
}

fn fill_cache(vm: Vm) {
    info!("filling the package cache");
    let dest = format!("file://{VM_CACHE}/nix?compression=zstd");
    if let Err(error) = nix(vm, FILL_CACHE, "hangar-cache", &[&dest, PROFILE]) {
        warn!("couldn't fill the package cache: {error}");
    }
}

fn apply(
    plan: Plan,
    mut install: impl FnMut(&str) -> Result<Option<String>>,
    mut save: impl FnMut(&Tracked) -> Result<()>,
) -> Result<Vec<String>> {
    let mut tracked = plan.keep;
    save(&tracked)?;
    let mut added = Vec::new();
    for installable in &plan.install {
        if let Some(element) = install(installable)? {
            tracked.insert(installable.clone(), element.clone());
            save(&tracked)?;
            added.push(element);
        }
    }
    Ok(added)
}

fn install(vm: Vm, installable: &str, cache: bool) -> Result<Option<String>> {
    info!("installing {installable}");
    let before = profile(vm)?;
    let args = install_args(installable, cache);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    nix(vm, &install_script(), "hangar-install", &args)
        .context(format!("installing {installable}"))?;
    Ok(profile(vm)?.difference(&before).next().cloned())
}

fn save(vm: Vm, tracked: &Tracked) -> Result<()> {
    let stored = json::stringify(tracked);
    let record = tracked_path();
    let save =
        guest::root_command(SAVE_TRACKED, "hangar-packages-save", &[&record]);
    guest::exec_root(vm.sandbox, vm.name, &save, Some(stored.as_bytes()))
        .map(drop)
}

fn plan(
    desired: &[String],
    tracked: &Tracked,
    profile: &BTreeSet<String>,
) -> Plan {
    let mut keep = Tracked::new();
    let mut remove = Vec::new();
    for (installable, element) in tracked {
        if !profile.contains(element) {
            continue;
        }
        if desired.contains(installable) {
            keep.insert(installable.clone(), element.clone());
        } else {
            remove.push(element.clone());
        }
    }
    let mut seen = BTreeSet::new();
    let install = desired
        .iter()
        .filter(|item| !keep.contains_key(*item) && seen.insert(*item))
        .cloned()
        .collect();
    Plan {
        remove,
        install,
        keep,
    }
}

#[derive(miniserde::Deserialize)]
struct Profile {
    elements: BTreeMap<String, json::Json>,
}

fn profile(vm: Vm) -> Result<BTreeSet<String>> {
    let list = nix(vm, LIST, "hangar-profile", &[PROFILE])?;
    let profile: Profile = json::from_str(&list).context("nix profile list")?;
    Ok(profile.elements.into_keys().collect())
}

/// The proxy env only, never a login shell's, so a bay's own profile can't
/// change what gets installed. Unfree is allowed only here: listing a
/// package in `packages` is the user accepting its license.
fn install_script() -> String {
    format!(
        "set -a && . {PROXY_ENV_FILE} && set +a && NIXPKGS_ALLOW_UNFREE=1 \
         exec nix profile add --impure --profile \"$@\""
    )
}

fn install_args(installable: &str, cache: bool) -> Vec<String> {
    let mut args = vec![PROFILE.to_string()];
    if cache {
        args.push("--extra-substituters".into());
        args.push(format!("file://{VM_CACHE}/nix?priority=10"));
    }
    args.push(installable.into());
    args
}

fn nix(vm: Vm, script: &str, name: &str, args: &[&str]) -> Result<String> {
    let script = format!("{NIX_PATH}{script}");
    let mut command = vec!["sh", "-c", &script, name];
    command.extend(args);
    let stdout = vm.sandbox.exec(vm.name, Some(PILOT), &command, None)?;
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::{
        FILL_CACHE, Plan, Tracked, apply, install_args, install_script, plan,
    };
    use crate::error::Error;
    use std::collections::BTreeSet;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    fn tracked(pairs: &[(&str, &str)]) -> Tracked {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn installs_missing_removes_unlisted_and_ignores_hand_installed() {
        let desired = strings(&["llm#codex", "nixpkgs#rtk", "nixpkgs#rtk"]);
        let ours = tracked(&[("llm#codex", "codex"), ("llm#claude", "claude")]);
        let profile: BTreeSet<String> =
            strings(&["codex", "claude", "htop"]).into_iter().collect();
        assert_eq!(
            plan(&desired, &ours, &profile),
            Plan {
                remove: strings(&["claude"]),
                install: strings(&["nixpkgs#rtk"]),
                keep: tracked(&[("llm#codex", "codex")]),
            }
        );
    }

    #[test]
    fn nothing_to_do_when_profile_matches() {
        let desired = strings(&["llm#codex"]);
        let ours = tracked(&[("llm#codex", "codex")]);
        let profile = strings(&["codex"]).into_iter().collect();
        let plan = plan(&desired, &ours, &profile);
        assert!(plan.remove.is_empty() && plan.install.is_empty());
    }

    #[test]
    fn elements_removed_by_hand_are_reinstalled() {
        let desired = strings(&["llm#codex"]);
        let ours = tracked(&[("llm#codex", "codex")]);
        let plan = plan(&desired, &ours, &BTreeSet::new());
        assert_eq!(plan.install, strings(&["llm#codex"]));
        assert!(plan.keep.is_empty());
    }

    #[test]
    fn install_takes_only_the_proxy_env() {
        assert_eq!(
            install_script(),
            "set -a && . /etc/hangar/proxy.env && set +a && \
             NIXPKGS_ALLOW_UNFREE=1 exec nix profile add --impure --profile \
             \"$@\""
        );
        assert_eq!(
            install_args("llm#claude-code", false),
            ["/nix/var/nix/profiles/hangar", "llm#claude-code"]
        );
    }

    #[test]
    fn with_the_cache_installs_try_it_first_and_still_need_signatures() {
        let command = install_args("llm#codex", true);
        let at = command
            .iter()
            .position(|arg| arg == "--extra-substituters")
            .unwrap();
        assert_eq!(command[at + 1], "file:///var/cache/hangar/nix?priority=10");
        assert_eq!(command.last().unwrap(), "llm#codex");
        assert!(command.iter().all(|arg| !arg.contains("trusted")
            && !arg.contains("require-sigs")
            && !arg.contains("no-check-sigs")));
        assert!(!FILL_CACHE.contains("no-check-sigs"));
    }

    #[test]
    fn a_failed_install_keeps_the_record_of_earlier_ones() {
        let plan = Plan {
            remove: Vec::new(),
            install: strings(&["a", "b"]),
            keep: tracked(&[("kept", "kept")]),
        };
        let mut saved = Vec::new();
        let result = apply(
            plan,
            |installable| match installable {
                "a" => Ok(Some("a-element".to_string())),
                _ => Err(Error::new("network down")),
            },
            |record| {
                saved.push(record.clone());
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(
            saved.last(),
            Some(&tracked(&[("kept", "kept"), ("a", "a-element")]))
        );
    }

    #[test]
    fn hand_installed_packages_are_not_recorded() {
        let plan = Plan {
            remove: Vec::new(),
            install: strings(&["a"]),
            keep: Tracked::new(),
        };
        let mut saved = Vec::new();
        let added = apply(
            plan,
            |_| Ok(None),
            |record| {
                saved.push(record.clone());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(saved, [Tracked::new()]);
        assert_eq!(added, Vec::<String>::new());
    }
}
