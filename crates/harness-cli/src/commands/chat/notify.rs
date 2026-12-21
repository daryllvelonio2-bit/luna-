//! Device notifications for the auto decision-model fallback.
//! Fire-and-forget OS toasts; every failure is swallowed so a missing
//! notification tool never breaks or delays the approval prompt.

use std::process::{Command, Stdio};

#[allow(dead_code)]
pub fn notify_fallback(reason: &str) {
    let title = "Luna needs your approval";
    let body = format!("Decision model didn't answer. {reason}");
    let body = truncate(&body, 240);

    #[cfg(target_os = "linux")]
    {
        let _ = Command::new("notify-send")
            .args(["-a", "Luna", "-u", "normal", title, &body])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "display notification \"{}\" with title \"{}\"",
            escape_applescript(&body),
            escape_applescript(title)
        );
        let _ = Command::new("osascript")
            .args(["-e", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let script = notify_powershell_script(title, &body);
        let _ = Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

#[allow(dead_code)]
fn truncate(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

#[cfg(target_os = "macos")]
fn escape_applescript(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(target_os = "windows")]
fn notify_powershell_script(title: &str, body: &str) -> String {
    let t = title.replace('\'', "''");
    let b = body.replace('\'', "''");
    format!(
        "[void][Windows.UI.Notifications.ToastNotificationManager,Windows.UI.Notifications,ContentType=WindowsRuntime]; \
         $x = [Windows.UI.Notifications.ToastNotification]::new((New-Object Windows.UI.Notifications.ToastTemplateXml 1).LoadXml('<toast><visual><binding template=\"ToastGeneric\"><text>{t}</text><text>{b}</text></binding></visual></toast>')); \
         [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('Luna').Show($x)"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_bounds_long_reasons() {
        assert_eq!(truncate("short", 240), "short");
        let long = "x".repeat(300);
        assert_eq!(truncate(&long, 240).chars().count(), 241);
    }

    #[test]
    fn notify_fallback_never_panics_on_weird_input() {
        notify_fallback("");
        notify_fallback("decision model errored (provider down)");
    }
}
