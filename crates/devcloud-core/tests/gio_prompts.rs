//! RC13 live deploy z5: the password reaches gio's Password prompt whichever prompts gio prints (it asks only for what the URL leaves open).
#![cfg(target_os = "linux")]
use devcloud_core::config::MountConfig;
use std::os::unix::fs::PermissionsExt;

/// A fake `gio`: prints the prompts of `$GIO_PROMPTS` in order, reads one answer per prompt and succeeds only if they are what a real mount needs.
const FAKE: &str = r#"#!/bin/bash
echo "Authentication Required"
want_user="$GIO_WANT_USER"; ok=1
for p in $GIO_PROMPTS; do
  case $p in
    user) printf 'User [x]: '; read -r a; [ "$a" = "$want_user" ] || ok=0 ;;
    domain) printf 'Domain [WORKGROUP]: '; read -r a; [ -z "$a" ] || ok=0 ;;
    password) printf 'Password: '; read -r a; [ "$a" = "s3cret" ] || ok=0 ;;
    *) printf '%s: ' "$p"; read -r a; ok=0 ;;
  esac
done
echo
if [ $ok = 1 ]; then exit 0; fi
echo "gio: could not mount: Invalid argument" >&2; exit 2
"#;

#[test]
fn password_is_typed_into_the_password_prompt_for_both_prompt_orders() {
    let t = tempfile::tempdir().unwrap();
    let bin = t.path().join("gio");
    std::fs::write(&bin, FAKE).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("PATH", format!("{}:{}", t.path().display(), std::env::var("PATH").unwrap()));
    std::env::set_var("GIO_WANT_USER", "kim");
    devcloud_core::mount::set_password_provider(Box::new(|_, u| (u == "kim").then(|| "s3cret".to_string())));
    let m = MountConfig { share_url: "smb://kim@nas/share".into(), mountpoint: None };
    for order in ["domain password", "user domain password"] {
        std::env::set_var("GIO_PROMPTS", order);
        devcloud_core::mount::ensure(&m).unwrap_or_else(|e| panic!("prompt order {order}: {e}"));
    }
    std::env::set_var("GIO_PROMPTS", "domain nickname password"); // a prompt nobody knows: gio gets EOF and the mount fails, it does not hang
    assert!(devcloud_core::mount::ensure(&m).is_err());
}
