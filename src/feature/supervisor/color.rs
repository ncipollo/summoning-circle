//! Asks managed processes for color. Their output goes to a log rather than a terminal, so
//! many tools would otherwise leave it plain.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;

use tokio::process::Command;

/// Honored by most tools that can be told to color output that isn't going to a terminal.
const FORCE: [(&str, &str); 3] = [
    ("FORCE_COLOR", "1"),
    ("CLICOLOR_FORCE", "1"),
    ("CARGO_TERM_COLOR", "always"),
];
/// launchd starts processes without `TERM`, which some tools take to mean no color.
const TERM: (&str, &str) = ("TERM", "xterm-256color");
const NO_COLOR: &str = "NO_COLOR";

/// Adds the color defaults to `command`. Call before applying a process's own `env`, so that
/// takes precedence.
pub fn apply(command: &mut Command, entry_env: Option<&BTreeMap<String, String>>) {
    command.envs(defaults(|key| env::var_os(key), entry_env));
}

/// The variables to add, given what the supervisor `inherited` and the entry's own `env`.
/// Anything already inherited is left as it is, and `NO_COLOR` turns this off.
fn defaults(
    inherited: impl Fn(&str) -> Option<OsString>,
    entry_env: Option<&BTreeMap<String, String>>,
) -> Vec<(&'static str, &'static str)> {
    let opted_out = inherited(NO_COLOR).is_some_and(|value| !value.is_empty())
        || entry_env
            .and_then(|env| env.get(NO_COLOR))
            .is_some_and(|value| !value.is_empty());
    if opted_out {
        return Vec::new();
    }

    FORCE
        .into_iter()
        .chain([TERM])
        .filter(|(key, _)| inherited(key).is_none())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::ffi::OsString;

    use super::defaults;

    fn inherited<'a>(vars: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        |key| {
            vars.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[test]
    fn forces_color_in_a_bare_environment() {
        let added = defaults(inherited(&[]), None);

        assert_eq!(
            added,
            [
                ("FORCE_COLOR", "1"),
                ("CLICOLOR_FORCE", "1"),
                ("CARGO_TERM_COLOR", "always"),
                ("TERM", "xterm-256color"),
            ]
        );
    }

    #[test]
    fn keeps_inherited_values() {
        let added = defaults(inherited(&[("TERM", "dumb"), ("FORCE_COLOR", "0")]), None);

        assert_eq!(
            added,
            [("CLICOLOR_FORCE", "1"), ("CARGO_TERM_COLOR", "always")]
        );
    }

    #[test]
    fn an_inherited_no_color_turns_it_off() {
        assert!(defaults(inherited(&[("NO_COLOR", "1")]), None).is_empty());
    }

    #[test]
    fn an_entry_no_color_turns_it_off() {
        let env = BTreeMap::from([("NO_COLOR".to_string(), "1".to_string())]);

        assert!(defaults(inherited(&[]), Some(&env)).is_empty());
    }

    #[test]
    fn an_empty_no_color_is_ignored() {
        assert!(!defaults(inherited(&[("NO_COLOR", "")]), None).is_empty());
    }
}
