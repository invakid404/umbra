//! CI reference inventory: any new spelling must be reviewed explicitly.
use std::collections::{BTreeMap, BTreeSet};

const EXPECTED: &[(&str, &str)] = &[
    ("Qualify packed spawn layouts and kernel-readable backing", "UMBRA_F247_EVIDENCE: /tmp/spawn-abi-247-${{ github.run_id }}-${{ github.run_attempt }}.json"),
    ("Preserve packed spawn boundary observations", "path: /tmp/spawn-abi-247-${{ github.run_id }}-${{ github.run_attempt }}.json"),
    ("Qualify native cleanup order", "UMBRA_NATIVE_CLEANUP_ORDER: /tmp/umbra-order-${{ github.run_id }}-${{ github.run_attempt }}"),
    ("Qualify native cleanup order", "UMBRA_FIX_271_EVIDENCE_FILE: /tmp/umbra-order-${{ github.run_id }}-${{ github.run_attempt }}.jsonl"),
    ("Qualify shutdown inventory and owner destruction", "UMBRA_FIX_271_EVIDENCE_FILE: /tmp/umbra-shutdown-${{ github.run_id }}-${{ github.run_attempt }}.jsonl"),
    ("Build the toy, edge, listing, Rust I/O, buffered-output, no-follow, symlink-read and process-lifecycle fixtures", "mkdir -p \"/tmp/slate-evidence-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT\""),
    ("Build the toy, edge, listing, Rust I/O, buffered-output, no-follow, symlink-read and process-lifecycle fixtures", "echo \"UMBRA_SLATE_EVIDENCE=/tmp/slate-evidence-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT\" >> \"$GITHUB_ENV\""),
    ("Build rank-15 alias fixtures", "echo \"UMBRA_SLATE_R15_EVIDENCE=/tmp/slate-evidence-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT/rank15-$GITHUB_RUN_ATTEMPT\" >> \"$GITHUB_ENV\""),
    ("Build pinned rank-14 SQLite fixture", "echo \"UMBRA_SLATE_R14_EVIDENCE=/tmp/slate-evidence-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT/rank14-$GITHUB_RUN_ATTEMPT\" >> \"$GITHUB_ENV\""),
    ("Build rank-17 native watcher fixtures", "echo \"UMBRA_SLATE_R17_EVIDENCE=/tmp/slate-evidence-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT/rank17-$GITHUB_RUN_ATTEMPT\" >> \"$GITHUB_ENV\""),
    ("Signal return-window rate reading", "UMBRA_F284_RATE_EVIDENCE: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/fix284-rate-${{ github.run_attempt }}.jsonl"),
    ("Packed spawn -- registered attach failure", "UMBRA_SLATE_EVIDENCE: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/spawn-attach-${{ github.run_attempt }}"),
    ("Packed spawn -- post-insertion completion failures", "UMBRA_SLATE_EVIDENCE: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/spawn-completion-${{ github.run_attempt }}"),
    ("Packed spawn -- inserted child teardown triggers", "UMBRA_SLATE_EVIDENCE: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/spawn-inserted-${{ github.run_attempt }}"),
    ("Packed spawn -- acquired child teardown triggers", "UMBRA_SLATE_EVIDENCE: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/spawn-acquired-${{ github.run_attempt }}"),
    ("Routed new-session answers, lifetimes and attach failures", "UMBRA_SLATE_EVIDENCE: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/routed-session"),
    ("Packed spawn -- group before registration and missing or conflicting births", "UMBRA_SLATE_EVIDENCE: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/spawn-groups"),
    ("Packed spawn -- provider exits held past the owner", "UMBRA_SLATE_EVIDENCE: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/spawn-provider-exits"),
    ("Packed spawn -- dropping a stopped birth must fail after clean drain", "UMBRA_SLATE_EVIDENCE: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/spawn-drop"),
    ("Packed spawn -- policy before Ready failure", "UMBRA_SLATE_EVIDENCE: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/spawn-policy-${{ github.run_attempt }}"),
    ("Packed spawn -- policy window teardown triggers", "UMBRA_SLATE_EVIDENCE: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/spawn-policy-triggers-${{ github.run_attempt }}"),
    ("Packed spawn -- guardian and region qualification", "UMBRA_SLATE_EVIDENCE: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/spawn-guardian-regions-${{ github.run_attempt }}"),
    ("Confirm routed shutdown before journal completion", "UMBRA_SLATE_EVIDENCE: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/shutdown-${{ github.run_attempt }}"),
    ("Confirm routed shutdown before journal completion", "UMBRA_FIX_271_EVIDENCE_FILE: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/shutdown-${{ github.run_attempt }}.jsonl"),
    ("Upload rank-12 readings", "name: slate-r12-readings-${{ github.run_id }}-${{ github.run_attempt }}"),
    ("Upload rank-12 readings", "path: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/C12-*"),
    ("Upload rank-15 alias readings", "name: rank15-alias-readings-${{ github.run_id }}-${{ github.run_attempt }}"),
    ("Upload rank-15 alias readings", "path: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/rank15-${{ github.run_attempt }}/C15-01"),
    ("Upload rank-14 readings", "name: rank14-sqlite-readings-${{ github.run_id }}-${{ github.run_attempt }}"),
    ("Upload rank-14 readings", "path: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/rank14-${{ github.run_attempt }}"),
    ("Upload rank-17 readings", "name: rank17-watcher-readings-${{ github.run_id }}-${{ github.run_attempt }}"),
    ("Upload rank-17 readings", "path: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/rank17-${{ github.run_attempt }}"),
    ("Upload rank-16 readings", "name: slate-r16-readings-${{ github.run_id }}-${{ github.run_attempt }}"),
    ("Upload rank-16 readings", "path: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/C16-*"),
    ("Upload rank-10 deferred readings", "name: slate-r10-deferred-readings-${{ github.run_id }}-${{ github.run_attempt }}"),
    ("Upload rank-10 deferred readings", "path: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}/C10-*-deferred"),
    ("Upload userspace slate evidence on failure", "name: userspace-slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}"),
    ("Upload userspace slate evidence on failure", "path: /tmp/slate-evidence-${{ github.run_id }}-${{ github.run_attempt }}"),
    ("Prune stale slate evidence roots from earlier runs", "find /tmp/ -maxdepth 1 -type d -name 'slate-evidence-*' -mtime +3 -print -exec rm -rf -- {} +"),
    ("Remove this attempt's qualification evidence files", "rm -f -- \"/tmp/spawn-abi-247-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT.json\""),
    ("Remove this attempt's qualification evidence files", "rm -rf -- \"/tmp/umbra-order-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT\""),
    ("Remove this attempt's qualification evidence files", "rm -f -- \"/tmp/umbra-order-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT.jsonl\""),
    ("Remove this attempt's qualification evidence files", "rm -rf -- \"/tmp/umbra-order-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT-emergency\""),
    ("Remove this attempt's qualification evidence files", "rm -f -- \"/tmp/umbra-order-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT.jsonl.emergency\""),
    ("Remove this attempt's qualification evidence files", "rm -f -- \"/tmp/umbra-shutdown-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT.jsonl\""),
    ("Remove this attempt's slate evidence root", "run: rm -rf -- \"/tmp/slate-evidence-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT\""),
 ];

/// Steps that remove stale roots left by earlier runs. They match every
/// attempt's root by name pattern, so they are the one place a slate-evidence
/// reference is meant to be the same across attempts.
const PRUNE_STEPS: &[&str] = &["Prune stale slate evidence roots from earlier runs"];

fn expand(text: &str, attempt: &str) -> String {
    let expanded = text
        .replace("${{ github.run_id }}", "12345")
        .replace("${{ github.run_attempt }}", attempt)
        .replace("$GITHUB_RUN_ID", "12345")
        .replace("$GITHUB_RUN_ATTEMPT", attempt)
        .replace("$GITHUB_ENV", "github-env");
    assert!(!expanded.contains('$'), "unsupported substitution: {text}");
    expanded
}

fn field(line: &str) -> &str {
    if line.starts_with("mkdir ") {
        return "mkdir";
    }
    if line.starts_with("echo ") {
        return line.split('=').next().unwrap();
    }
    line.split(':').next().unwrap()
}

#[test]
fn slate_evidence_root_is_attempt_scoped() {
    let workflow = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../.github/workflows/ci.yml"
    ))
    .unwrap();
    let mut blocks: Vec<(&str, Vec<&str>)> = vec![("", Vec::new())];
    for line in workflow.lines() {
        if let Some(name) = line.strip_prefix("      - name: ") {
            blocks.push((name, Vec::new()));
        } else {
            blocks.last_mut().unwrap().1.push(line);
        }
    }
    let mut actual = BTreeMap::new();
    for (step, lines) in &blocks {
        let slate_upload = lines
            .iter()
            .any(|line| line.contains("/tmp/slate-evidence"))
            && lines
                .iter()
                .any(|line| line.contains("uses: actions/upload-artifact@"));
        for line in lines {
            let text = line.trim();
            if text.contains("slate-evidence")
                || (slate_upload && text.starts_with("name:"))
                || (text.contains("/tmp/")
                    && (text.contains("github.run_id") || text.contains("$GITHUB_RUN_ID")))
            {
                assert!(
                    actual.insert((*step, field(text)), text).is_none(),
                    "duplicate field {step}: {text}"
                );
            }
        }
    }
    let expected: BTreeMap<_, _> = EXPECTED
        .iter()
        .map(|(step, text)| ((*step, field(text)), *text))
        .collect();
    assert_eq!(expected.len(), EXPECTED.len(), "duplicate inventory key");
    assert_eq!(
        actual.keys().collect::<BTreeSet<_>>(),
        expected.keys().collect::<BTreeSet<_>>(),
        "reference inventory changed"
    );
    let mut failures = Vec::new();
    for (key, template) in expected {
        let value = actual[&key];
        for attempt in ["1", "2"] {
            let got = expand(value, attempt);
            let want = expand(template, attempt);
            if got != want {
                failures.push(format!(
                    "{} / {} attempt {attempt}: {got:?} != {want:?}",
                    key.0, key.1
                ));
            }
        }
        if (value.contains("slate-evidence") || (key.1 == "name" && key.0.starts_with("Upload")))
            && !PRUNE_STEPS.contains(&key.0)
            && expand(value, "1") == expand(value, "2")
        {
            failures.push(format!("{} / {} collides across attempts", key.0, key.1));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
