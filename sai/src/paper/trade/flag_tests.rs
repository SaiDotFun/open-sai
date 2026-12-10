use std::collections::BTreeSet;

use clap::{Command, CommandFactory};

use crate::Cli;

fn flags(command: &Command) -> BTreeSet<&str> {
    command
        .get_arguments()
        .filter_map(|arg| arg.get_long())
        .filter(|flag| !matches!(*flag, "help" | "json"))
        .collect()
}

#[test]
fn paper_trade_and_intent_flags_match_live() {
    let mut cli = Cli::command();
    cli.build();
    let paper = cli.find_subcommand("paper").unwrap();
    for area in ["trade", "intent"] {
        let live = cli.find_subcommand(area).unwrap();
        let paper = paper.find_subcommand(area).unwrap();
        for twin in paper.get_subcommands() {
            let name = twin.get_name();
            let mut expected = flags(live.find_subcommand(name).unwrap());
            if area == "trade" {
                for live_only in ["preview-digest", "allow-concurrent-open", "dry-run"] {
                    expected.remove(live_only);
                }
                expected.insert("reason");
            }
            assert_eq!(flags(twin), expected, "paper {area} {name}");
        }
    }
}
