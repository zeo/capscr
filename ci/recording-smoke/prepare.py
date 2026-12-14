"""Instrument only the synthetic GIF smoke checkout. No changes to the arm-only test."""
import os
from pathlib import Path
import runpy

here = Path(__file__).resolve().parent
control = here.parent / "recording-control"
insert = runpy.run_path(str(control / "observe.py"))["insert"]


def prepare():
    # Reuse the validated PID-owned native drag helper, not the arm-only
    # workflow, its config, or its recording-abort instrumentation.
    probe = (control / "probe.ps1").read_text(encoding="utf-8")
    helpers = probe[probe.index("Add-Type @'"):probe.index("function Test-Arm(")]
    (here / "native.ps1").write_text(helpers, encoding="utf-8")

    with Path("src/main.rs").open("a", encoding="utf-8") as main:
        main.write("""
fn gif_mark(event: &str) {
    let dir = std::path::PathBuf::from(std::env::var_os("CAPSCR_HOME").unwrap());
    std::fs::write(dir.join(event), b"ok").unwrap();
}
""")
    recording = "src/commands/recording.rs"
    insert(recording, "let mut recorder = GifRecorder::new(settings).with_region(region);",
           """
    let profile = std::path::PathBuf::from(std::env::var_os("CAPSCR_HOME").unwrap());
    let temp = std::path::PathBuf::from(std::env::var_os("RUNNER_TEMP").unwrap());
    if std::env::var("RUNNER_ENVIRONMENT").ok().as_deref() != Some("github-hosted")
        || profile.parent() != Some(temp.as_path())
        || !profile.join("fixture-ready").is_file()
        || !matches!(task.capture_mode, TaskCaptureMode::RegionGif)
        || !matches!(task.post_action, TaskPostAction::SaveFile)
        || task.id != "gif-save" || cfg.capture.record_audio || cfg.capture.record_mic
        || cfg.ui.copy_to_clipboard || !cfg.ui.free_memory_when_hidden
        || cfg.output.directory != profile.join("output")
        || cfg.capture.gif_max_duration_secs != 15
        || region != Rectangle::new(80, 80, 360, 240)
    {
        crate::gif_mark("unsafe-settings");
        anyhow::bail!("unexpected synthetic recording settings");
    }
    std::fs::remove_file(profile.join("fixture-ready"))?;
    crate::gif_mark("checked");
""")
    insert(recording, 'app.emit("capscr://recording-started", task.id.clone());',
           'crate::gif_mark("started");')
    insert(recording, 'rec.stop();\n        *active = None;', 'crate::gif_mark("user-stop");')
    insert(recording, 'apply_gif_post_action(task, app, &path, &cfg);',
           'crate::gif_mark("saved");')
    insert(recording, 'app.emit("capscr://recording-stopped", task.id.clone());',
           'crate::gif_mark("finished");')
    bar = "src/recbar.rs"
    insert(bar, 'recorder.set_paused(paused);',
           'crate::gif_mark(if paused { "paused" } else { "resumed" });')
    if Path("src/recbar/lease.rs").is_file():
        insert(bar, 'if !release_enabled() || SESSION.lock().unwrap().is_some() {',
               'crate::gif_mark("timer-skipped");')
        insert(bar, 'pub fn closed(app: &AppHandle) {', 'crate::gif_mark("bar-closed");')


if __name__ == "__main__":
    if os.name != "nt" or os.getenv("RUNNER_ENVIRONMENT") != "github-hosted":
        raise RuntimeError("Requires disposable hosted Windows checkout")
    prepare()
