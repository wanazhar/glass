//! Screenshots of the computer Marble runs on, for `glass.screen.capture`.

use std::path::Path;
use std::process::Command;

/// Capture the main display as PNG bytes, using `dir` for the file.
pub fn screenshot(dir: &Path) -> Result<Vec<u8>, String> {
    std::fs::create_dir_all(dir).map_err(|error| format!("cannot prepare a capture: {error}"))?;
    let path = dir.join(format!("capture-{}.png", crate::next_request_id()));
    let target = path.to_string_lossy().into_owned();
    let attempts: Vec<(&str, Vec<String>)> = if cfg!(target_os = "macos") {
        vec![(
            "screencapture",
            vec!["-x".into(), "-t".into(), "png".into(), target.clone()],
        )]
    } else {
        vec![
            ("grim", vec![target.clone()]),
            ("gnome-screenshot", vec!["-f".into(), target.clone()]),
            ("scrot", vec!["-o".into(), target.clone()]),
            (
                "import",
                vec!["-window".into(), "root".into(), target.clone()],
            ),
        ]
    };
    let mut last = String::from("no screenshot tool is installed on this computer");
    for (program, args) in attempts {
        match Command::new(program).args(&args).output() {
            Ok(output) if output.status.success() => match std::fs::read(&path) {
                Ok(bytes) if !bytes.is_empty() => {
                    let _ = std::fs::remove_file(&path);
                    return Ok(bytes);
                }
                _ => {
                    last = format!(
                        "{program} produced no image; screen recording permission may be off"
                    )
                }
            },
            Ok(output) => {
                last = format!(
                    "{program} could not capture the screen: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            Err(_) => {}
        }
    }
    Err(last)
}
