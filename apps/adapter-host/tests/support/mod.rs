use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

/// Zählt die Artefakte eines Hosts ohne die Lebensfähigkeitsnachweise.
///
/// Ein Neustart schreibt einen neuen Herzschlag in den Core. Aussagen über
/// Arbeitsartefakte zählen deshalb nur den Rest: Der Herzschlag belegt
/// Lebensfähigkeit und gehört nicht zum Ergebnis einer Aufgabe.
#[allow(dead_code)]
pub fn artifacts_without_liveness(host: &arcs_host::Host) -> usize {
    host.store()
        .committed_after(0)
        .unwrap()
        .iter()
        .filter(|committed| committed.artifact.schema_id.0 != "arcs.host_heartbeat.v1")
        .count()
}

#[allow(dead_code)]
pub fn wait_for_interrupted_checkpoint(
    mut tick: impl FnMut() -> Result<arcs_host::task_runtime::TickReport, arcs_host::HostError>,
) {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match tick() {
            Err(arcs_host::HostError::Store(_)) => return,
            Err(error) => panic!("unexpected failure before checkpoint: {error}"),
            Ok(_) => {}
        }
        assert!(Instant::now() < deadline, "checkpoint was not reached");
        std::thread::sleep(Duration::from_millis(3));
    }
}

/// Cargo setzt CARGO_BIN_EXE nur für Binaries des eigenen Pakets. Die
/// Prozess-Tests bauen die separaten Adapter einmal je Testsuite und führen
/// anschließend deren echte Programme direkt aus, ohne Cargo als Transport.
pub fn adapter_binary(name: &str) -> PathBuf {
    static BINARIES: OnceLock<PathBuf> = OnceLock::new();
    let directory = BINARIES.get_or_init(|| {
        let executable = std::env::current_exe().expect("test executable path");
        let profile_directory = executable.parent().unwrap().parent().unwrap();
        let target_directory = profile_directory.parent().unwrap();
        let mut cargo = Command::new(env!("CARGO"));
        cargo
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args([
                "build",
                "--offline",
                "--locked",
                "--bins",
                "-p",
                "arcs-simulated-sensor",
                "-p",
                "arcs-simulated-fan",
                "-p",
                "arcs-file-data",
                "-p",
                "arcs-normalize-number",
                "-p",
                "arcs-file-output",
                "-p",
                "arcs-workspace-check",
                "-p",
                "arcs-json-report",
                "-p",
                "arcs-json-input",
                "-p",
                "arcs-example-reasoner",
                "-p",
                "arcs-formal-check",
                "--target-dir",
            ])
            .arg(target_directory);
        match profile_directory.file_name().and_then(|name| name.to_str()) {
            Some("debug") => {}
            Some(profile) => {
                cargo.args(["--profile", profile]);
            }
            None => panic!("cannot determine Cargo profile"),
        }
        let build = cargo.output().expect("build external adapters");
        assert!(
            build.status.success(),
            "{}",
            String::from_utf8_lossy(&build.stderr)
        );
        profile_directory.to_path_buf()
    });
    directory.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}
