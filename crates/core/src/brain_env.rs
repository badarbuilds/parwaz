//! Settings injection for a spawned brain: extra environment variables
//! and an explicit config-file path, supplied by the caller (the GUI's
//! settings store) and applied by whoever builds the brain's
//! [`Command`] (today `freefall-windows`' `brain::command`).
//!
//! This type lives in core so the session/settings lanes and the
//! Windows spawn lane share one contract without core depending on any
//! OS crate. It carries values only — it never reads the process
//! environment, the filesystem, or a credential store, and its
//! [`Debug`] impl prints variable names only, because values are
//! routinely API keys and must not reach logs or history.
//!
//! Rules enforced here, so no caller can break the spawn invariants:
//!
//! - The owner-token and exit-with-app variables are owned by the
//!   spawner; settings may neither set nor remove them.
//! - Variable names must be non-empty and free of `=` and NUL; values
//!   must be free of NUL (both would make `Command` panic or silently
//!   truncate on some platforms).
//! - Setting a variable twice keeps the last value; removing a
//!   variable (`env_remove` on the child) and setting it are mutually
//!   exclusive, last operation wins. Removal matters when the parent
//!   process environment holds a stale provider key that the current
//!   settings no longer select: without it the brain would inherit
//!   that key even though the UI says another provider is active.
//! - The config path, when set, is passed as `--config <path>` — the
//!   brain CLI's explicit, fully-trusted config (unlike a
//!   working-directory `freefall.toml`, which the brain distrusts).
//!   The caller owns creating/validating that file; an empty path is
//!   rejected here.

use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::owner;

/// Set by the spawner so the brain exits when its stdin pipe closes.
pub const EXIT_WITH_APP_ENV: &str = "FREEFALL_EXIT_WITH_APP";

/// Variables only the brain spawner may control.
const RESERVED: [&str; 2] = [owner::TOKEN_ENV, EXIT_WITH_APP_ENV];

/// Extra environment + config path for one brain spawn. See module docs.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct BrainSpawnEnv {
    /// Variables to set on the child, in first-set order, last value wins.
    extra_env: Vec<(String, String)>,
    /// Variables to remove from the child's inherited environment.
    removed_env: Vec<String>,
    config_path: Option<PathBuf>,
}

fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.contains('=') || name.contains('\0') {
        return Err(format!("invalid environment variable name {name:?}"));
    }
    if RESERVED.contains(&name) {
        return Err(format!(
            "{name} is set by the brain spawner and cannot come from settings"
        ));
    }
    Ok(())
}

impl BrainSpawnEnv {
    /// Build from caller-supplied pairs and an optional config path,
    /// validating everything (see module docs). Duplicate names keep
    /// the last value.
    pub fn new<I, K, V>(extra_env: I, config_path: Option<PathBuf>) -> Result<Self, String>
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let mut env = BrainSpawnEnv::default();
        for (name, value) in extra_env {
            env.set_env(name.into(), value.into())?;
        }
        env.set_config_path(config_path)?;
        Ok(env)
    }

    /// Set (or replace) one variable on the child. Cancels any pending
    /// removal of the same name.
    pub fn set_env(
        &mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<(), String> {
        let (name, value) = (name.into(), value.into());
        check_name(&name)?;
        if value.contains('\0') {
            return Err(format!("value for {name} contains a NUL byte"));
        }
        self.removed_env.retain(|n| n != &name);
        match self.extra_env.iter_mut().find(|(n, _)| n == &name) {
            Some(slot) => slot.1 = value,
            None => self.extra_env.push((name, value)),
        }
        Ok(())
    }

    /// Remove one variable from the child's inherited environment
    /// (`Command::env_remove`). Cancels any pending set of the name.
    pub fn remove_env(&mut self, name: impl Into<String>) -> Result<(), String> {
        let name = name.into();
        check_name(&name)?;
        self.extra_env.retain(|(n, _)| n != &name);
        if !self.removed_env.contains(&name) {
            self.removed_env.push(name);
        }
        Ok(())
    }

    /// Set or clear the explicit brain config path (`--config <path>`).
    pub fn set_config_path(&mut self, config_path: Option<PathBuf>) -> Result<(), String> {
        if let Some(path) = &config_path
            && path.as_os_str().is_empty()
        {
            return Err("brain config path must not be empty".into());
        }
        self.config_path = config_path;
        Ok(())
    }

    /// Variables to set, in first-set order. Values may be secrets:
    /// do not log them.
    pub fn extra_env(&self) -> &[(String, String)] {
        &self.extra_env
    }

    /// Variables to remove from the inherited environment.
    pub fn removed_env(&self) -> &[String] {
        &self.removed_env
    }

    /// The explicit config path, if the caller supplied one.
    pub fn config_path(&self) -> Option<&Path> {
        self.config_path.as_deref()
    }

    /// True when applying this changes nothing (no sets, no removals,
    /// no config path) — the spawner may skip it entirely.
    pub fn is_empty(&self) -> bool {
        self.extra_env.is_empty() && self.removed_env.is_empty() && self.config_path.is_none()
    }

    /// Apply only the environment part to a brain [`Command`]: sets
    /// first, then removals (the two sets are disjoint by construction).
    pub fn apply_env(&self, cmd: &mut Command) {
        for (name, value) in &self.extra_env {
            cmd.env(name, value);
        }
        for name in &self.removed_env {
            cmd.env_remove(name);
        }
    }

    /// Apply the environment and, when a config path is set, append
    /// `--config <path>` to the command's arguments.
    ///
    /// Call this AFTER the `serve` arguments are in place: `--config`
    /// is a `serve` subcommand flag, so appending it before `serve`
    /// would make the brain CLI reject the invocation.
    pub fn apply_to_command(&self, cmd: &mut Command) {
        self.apply_env(cmd);
        if let Some(path) = &self.config_path {
            cmd.arg("--config").arg(path);
        }
    }
}

/// Names only, never values: values are routinely API keys.
impl fmt::Debug for BrainSpawnEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrainSpawnEnv")
            .field(
                "extra_env",
                &self.extra_env.iter().map(|(n, _)| n).collect::<Vec<_>>(),
            )
            .field("removed_env", &self.removed_env)
            .field("config_path", &self.config_path)
            .finish()
    }
}

/// The config path as the brain CLI receives it, for callers that
/// build arguments themselves instead of using
/// [`BrainSpawnEnv::apply_to_command`].
pub fn config_arg(path: &Path) -> [&OsStr; 2] {
    [OsStr::new("--config"), path.as_os_str()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_value_wins_and_set_remove_cancel_each_other() {
        let mut env =
            BrainSpawnEnv::new([("GEMINI_API_KEY", "one"), ("GEMINI_API_KEY", "two")], None)
                .unwrap();
        assert_eq!(
            env.extra_env(),
            [("GEMINI_API_KEY".to_string(), "two".to_string())]
        );
        env.remove_env("GEMINI_API_KEY").unwrap();
        assert!(env.extra_env().is_empty());
        assert_eq!(env.removed_env(), ["GEMINI_API_KEY"]);
        env.set_env("GEMINI_API_KEY", "three").unwrap();
        assert!(env.removed_env().is_empty());
        assert_eq!(env.extra_env()[0].1, "three");
        assert!(!env.is_empty());
        assert!(BrainSpawnEnv::default().is_empty());
    }

    #[test]
    fn spawner_owned_and_malformed_names_are_rejected() {
        for name in [owner::TOKEN_ENV, EXIT_WITH_APP_ENV, "", "A=B", "A\0B"] {
            assert!(
                BrainSpawnEnv::default().set_env(name, "x").is_err(),
                "{name:?}"
            );
            assert!(
                BrainSpawnEnv::default().remove_env(name).is_err(),
                "{name:?}"
            );
        }
        assert!(BrainSpawnEnv::default().set_env("OK_NAME", "a\0b").is_err());
        assert!(
            BrainSpawnEnv::default()
                .set_config_path(Some(PathBuf::new()))
                .is_err()
        );
    }

    #[test]
    fn apply_sets_removes_and_appends_config_after_serve_args() {
        let mut env = BrainSpawnEnv::new(
            [("FREEFALL_PROVIDER", "gemini:gemini-3.5-flash-lite")],
            Some(PathBuf::from("C:/Parwaz/brain.toml")),
        )
        .unwrap();
        env.remove_env("OPENAI_API_KEY").unwrap();
        let mut cmd = Command::new("python");
        cmd.args(["-I", "-B", "-m", "freefall.cli", "serve", "--port", "8765"]);
        env.apply_to_command(&mut cmd);
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "-I",
                "-B",
                "-m",
                "freefall.cli",
                "serve",
                "--port",
                "8765",
                "--config",
                "C:/Parwaz/brain.toml"
            ]
        );
        let vars: Vec<(String, Option<String>)> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert!(vars.contains(&(
            "FREEFALL_PROVIDER".into(),
            Some("gemini:gemini-3.5-flash-lite".into())
        )));
        assert!(
            vars.contains(&("OPENAI_API_KEY".into(), None)),
            "removal: {vars:?}"
        );
    }

    #[test]
    fn debug_never_shows_values() {
        let env = BrainSpawnEnv::new([("GEMINI_API_KEY", "secret-value")], None).unwrap();
        let shown = format!("{env:?}");
        assert!(shown.contains("GEMINI_API_KEY"), "{shown}");
        assert!(!shown.contains("secret-value"), "{shown}");
    }
}
