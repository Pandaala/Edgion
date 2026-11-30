use super::Cli;
use clap::{error::ErrorKind, Parser};

#[test]
fn both_help_forms_identify_each_configuration_view() {
    for flag in ["-h", "--help"] {
        let help = Cli::try_parse_from(["edgion-cli", flag]).unwrap_err();
        assert_eq!(help.kind(), ErrorKind::DisplayHelp);
        let help = help.to_string();
        for (target, view) in [
            ("center", "Controller source configuration"),
            ("server", "Controller published cache"),
            ("client", "Gateway instance cache"),
        ] {
            assert!(
                help.lines().any(|line| line.contains(target) && line.contains(view)),
                "{flag} should identify the {target} view"
            );
        }
    }
}
