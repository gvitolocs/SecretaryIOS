//! `deploy/targets.tsv` names lucina-agentd on nezopt and on tetris, and the tetris
//! recipe, unit and sample hosts table agree with that row.

use std::path::PathBuf;

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

#[test]
fn targets_tsv_has_lucina_agentd_on_nezopt_and_tetris() {
    let t = read("deploy/targets.tsv");
    let nezopt = t
        .lines()
        .find(|l| l.starts_with("lucina-agentd\t"))
        .expect("lucina-agentd row");
    assert!(nezopt.contains("\tnezopt\t"), "{nezopt}");
    let tetris = t
        .lines()
        .find(|l| l.starts_with("lucina-agentd-tetris\t"))
        .expect("lucina-agentd-tetris row");
    let cols: Vec<&str> = tetris.split('\t').collect();
    assert_eq!(cols[1], "tetris", "{tetris}");
    assert_eq!(cols.get(3).copied(), Some("disabled"), "{tetris}");
    assert!(
        cols[2].contains("deploy/lucina-agentd-tetris.service"),
        "{tetris}"
    );
    assert!(cols[2].contains("crates/lucina-agentd"), "{tetris}");
}

#[test]
fn tetris_recipe_unit_and_hosts_table_agree() {
    let pipe = read(".lucina/pipeline.toml");
    assert!(pipe.contains("[deploy.lucina-agentd-tetris]"), "{pipe}");
    assert!(pipe.contains("deploy/lucina-agentd/install-tetris.sh"));
    let unit = read("deploy/lucina-agentd-tetris.service");
    assert!(unit.contains("LUCINA_AGENTD_COORDINATOR=tetris"));
    assert!(unit.contains("--listen 127.0.0.1:6768"));
    assert!(!unit.to_lowercase().contains("user=root"));
    let install = read("deploy/lucina-agentd/install-tetris.sh");
    assert!(install.contains("TETRIS_USER:-tetris"));
    assert!(install.contains("refusing to install lucina-agentd as root"));
    let hosts = read("deploy/lucina-agentd/hosts-tetris.toml");
    let table = lucina_agentd::hosts::HostTable::parse(&hosts).unwrap();
    assert_eq!(table.coordinator(), "tetris");
    assert!(table.is_local("tetris"));
    assert!(matches!(
        table.resolve("surya").unwrap(),
        lucina_agentd::hosts::Target::Remote(_)
    ));
    assert!(matches!(
        table.resolve("nezopt").unwrap(),
        lucina_agentd::hosts::Target::Remote(_)
    ));
}
