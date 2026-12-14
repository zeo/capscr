"""Instrument a disposable Windows diagnostic checkout, not a shipping build."""
import os
from pathlib import Path


def insert(file, needle, observation, *, bind_error=False):
    path = Path(file)
    src = path.read_text(encoding="utf-8")
    if src.count(needle) != 1:
        raise RuntimeError(f"Stale recording probe: {file}: {needle}")
    anchor = needle.replace("Err(_)", "Err(probe_error)") if bind_error else needle
    path.write_text(src.replace(needle, anchor + "\n" + observation), encoding="utf-8")


def instrument():
    # Keep only lifecycle markers in the runner's private test profile.
    with Path("src/main.rs").open("a", encoding="utf-8") as main:
        main.write("""
fn arm_probe(line: &str) {
    use std::io::Write;
    static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = WRITER.lock().unwrap();
    let dir = std::path::PathBuf::from(std::env::var_os("CAPSCR_HOME").unwrap());
    let mut trace = std::fs::OpenOptions::new().create(true).append(true)
        .open(dir.join("arm.trace")).unwrap();
    writeln!(trace, "{line}").unwrap();
}
""")
    selector = "src/overlay/unified.rs"
    insert(selector, "MOUSE_DOWN.store(true, Ordering::SeqCst);",
           'crate::arm_probe(&format!("down {} {}", pt.x, pt.y));')
    insert(selector, "let dx = (ex - sx).abs();",
           'crate::arm_probe(&format!("up {} {}", ex, ey));')
    recording = "src/commands/recording.rs"
    insert(recording, "let selection = UnifiedSelector::select(None);",
           'crate::arm_probe(&format!("selection {selection:?}"));')
    insert(recording, "crate::recbar::arm(app, task, region);",
           'crate::arm_probe("arm returned");')
    # A safety stop before any actual recording, even on an accidental start.
    insert(recording, "pub(crate) fn start_gif_recording(\n    task: &CaptureTask,\n"
           "    app: &AppHandle,\n    region: Rectangle,\n) -> anyhow::Result<()> {",
           'if std::env::var_os("CAPSCR_HOME").is_some() {\n'
           '    crate::arm_probe("unexpected start");\n'
           '    anyhow::bail!("recording disabled in diagnostic");\n}')
    bar = "src/recbar.rs"
    insert(bar, "BAR_HWND.store(hwnd, Ordering::SeqCst);",
           'crate::arm_probe(&format!("bar opened {hwnd}"));')
    if Path("src/recbar/lease.rs").is_file():
        insert(bar, "pub fn closed(app: &AppHandle) {", 'crate::arm_probe("bar closed");')
    frame = "src/overlay/recording.rs"
    insert(frame, "pub fn arm(region: Rectangle, on_event: EventCallback) {",
           'crate::arm_probe(&format!("region {} {} {} {}; prior running={}", '
           'region.x, region.y, region.width, region.height, RUNNING.load(Ordering::SeqCst)));')
    insert(frame, "if RUNNING.swap(true, Ordering::SeqCst) {",
           'crate::arm_probe("prior frame guard rejected arm");')
    insert(frame, "fn run_overlay_loop() {", 'crate::arm_probe("frame thread entered");')
    insert(frame, "Ok(i) => i,\n                Err(_) => {",
           'crate::arm_probe(&format!("GetModuleHandleW failed: {probe_error:?}"));', bind_error=True)
    insert(frame, "Ok(h) => h,\n                Err(_) => {",
           'crate::arm_probe(&format!("CreateWindowExW failed: {probe_error:?}"));', bind_error=True)
    insert(frame, "*OVERLAY_HWND.lock().unwrap() = Some(hwnd.0 as isize);",
           'crate::arm_probe(&format!("created frame {}", hwnd.0 as isize));')
    insert(frame, "RUNNING.store(false, Ordering::SeqCst);",
           'crate::arm_probe("frame cleared");')


if __name__ == "__main__":
    if os.name != "nt" or os.getenv("RUNNER_ENVIRONMENT") != "github-hosted":
        raise RuntimeError("Requires disposable hosted Windows checkout")
    instrument()
