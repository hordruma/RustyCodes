//! Relationship layer: who each anti-abuse rule treats as related.
//!
//! Reads `relationships.json` from the build folder (a matrix built by hand from the
//! statute text, with verbatim quotes) and turns it into TypeQL inserts. Each rule is
//! linked to its section, to the kinds of relative it covers (with a coverage code),
//! and to the entity-relationship scenarios it catches or misses.

use anyhow::Result;
use serde::Deserialize;
use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use crate::load::q;

#[derive(Deserialize)]
pub struct Rule {
    pub id: String,
    pub section: String,
    pub effect: String,
    pub threshold: String,
    pub measure: String,
    pub attribution: String,
    pub quotes: Vec<String>,
}

#[derive(Deserialize)]
pub struct Coverage {
    pub rule: String,
    pub relative: String,
    pub code: String,
}

#[derive(Deserialize)]
pub struct Scenario {
    pub id: String,
    pub description: String,
    pub caught: Vec<String>,
    pub not_caught: Vec<String>,
    pub uncertain: Vec<String>,
}

#[derive(Deserialize)]
pub struct Relationships {
    pub rules: Vec<Rule>,
    pub coverage: Vec<Coverage>,
    pub scenarios: Vec<Scenario>,
}

pub fn read(path: &Path) -> Result<Relationships> {
    Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
}

pub fn batches(r: &Relationships, known: &HashSet<String>) -> Vec<(&'static str, Vec<String>)> {
    let rules = r
        .rules
        .iter()
        .map(|x| {
            let mut s = format!(
                "insert $r isa relationship-rule, has identifier {}, has rule-effect {}, has threshold-text {}, has ownership-measure {}, has attribution-text {}",
                q(&x.id),
                q(&x.effect),
                q(&x.threshold),
                q(&x.measure),
                q(&x.attribution)
            );
            for t in &x.quotes {
                s.push_str(&format!(", has quote-text {}", q(t)));
            }
            s.push(';');
            s
        })
        .collect();
    let sources = r
        .rules
        .iter()
        .filter_map(|x| {
            let sec = format!("/us/usc/t26/s{}", x.section);
            known.contains(&sec).then(|| {
                format!(
                    "match $r isa relationship-rule, has identifier {}; $s isa section, has identifier {}; insert $x isa rule-source, links (rule: $r, source: $s);",
                    q(&x.id),
                    q(&sec)
                )
            })
        })
        .collect();
    let kin: BTreeSet<&str> = r.coverage.iter().map(|c| c.relative.as_str()).collect();
    let kin_inserts = kin.iter().map(|k| format!("insert $k isa kinship, has identifier {};", q(k))).collect();
    let covering = r
        .coverage
        .iter()
        .map(|c| {
            format!(
                "match $r isa relationship-rule, has identifier {}; $k isa kinship, has identifier {}; insert $x isa covering, links (rule: $r, relative: $k), has coverage-code {};",
                q(&c.rule),
                q(&c.relative),
                q(&c.code)
            )
        })
        .collect();
    let scenarios = r
        .scenarios
        .iter()
        .map(|s| format!("insert $s isa scenario, has identifier {}, has description {};", q(&s.id), q(&s.description)))
        .collect();
    let mut catching = vec![];
    for s in &r.scenarios {
        for (list, outcome) in [(&s.caught, "caught"), (&s.not_caught, "not-caught"), (&s.uncertain, "uncertain")] {
            for rule in list {
                catching.push(format!(
                    "match $r isa relationship-rule, has identifier {}; $s isa scenario, has identifier {}; insert $x isa catching, links (rule: $r, scenario: $s), has outcome {};",
                    q(rule),
                    q(&s.id),
                    q(outcome)
                ));
            }
        }
    }
    vec![
        ("90-relationship-rules", rules),
        ("91-rule-sources", sources),
        ("92-kinships", kin_inserts),
        ("93-covering", covering),
        ("94-scenarios", scenarios),
        ("95-catching", catching),
    ]
}
