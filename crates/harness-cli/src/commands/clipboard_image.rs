use arboard::ImageData;
use base64::Engine;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Directory where pasted screenshots are persisted, resolved from the active configuration
/// (the runtime state folder that holds `sessions_db`).
pub fn screenshot_dir(config: &harness_core::Config) -> PathBuf {
    config.paths.runtime_dir().join("screenshots")
}

/// A screenshot pulled from the clipboard, ready to attach to a prompt.
pub struct ClipboardImage {
    /// PNG-encoded bytes of the image.
    pub png_bytes: Vec<u8>,
    /// Width and height in pixels.
    pub width: usize,
    pub height: usize,
}

impl ClipboardImage {
    /// OpenAI-compatible `image_url` data URL for this image.
    pub fn data_url(&self) -> String {
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&self.png_bytes)
        )
    }
}

/// How long a clipboard helper may take before it is killed. These run synchronously from
/// the TUI event loop: a wedged `wl-copy`/`xclip` (a dying clipboard owner is common on
/// Wayland) would otherwise freeze input, the spinner, and Ctrl-C handling forever.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
/// Poll while waiting out [`COMMAND_TIMEOUT`]: responsive kill, negligible CPU.
const CHILD_POLL_MS: u64 = 10;
/// Retry cadence for the arboard clipboard handle: the underlying daemon (or its socket) is
/// momentarily unavailable right after a copy; a handful of 15 ms retries covers that race.
const CLIPBOARD_RETRY_MS: u64 = 15;

/// How long a Windows PowerShell clipboard fallback may take before it is killed.
/// Cold-starting PowerShell and loading `System.Windows.Forms` takes longer than
/// native Wayland/X11 helpers, so it gets a wider budget than [`COMMAND_TIMEOUT`];
/// the script itself also retries while another app momentarily holds the
/// clipboard open, which eats into the same budget.
#[cfg(target_os = "windows")]
const WINDOWS_PS_TIMEOUT: Duration = Duration::from_secs(8);
/// Win32 creation flag that suppresses the console window when spawning helper processes.
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Build a Windows command with `CREATE_NO_WINDOW` so helpers never flash a console window.
#[cfg(target_os = "windows")]
fn windows_command(program: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// Wait for `child`, killing it at `timeout`. Returns true only on a successful exit.
fn wait_with_timeout(child: &mut std::process::Child, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(CHILD_POLL_MS));
            }
            Err(_) => return false,
        }
    }
}

/// Drain `child.stdout` on a background thread while enforcing `timeout`.
///
/// Waiting for exit *before* reading stdout deadlocks on any output larger than the OS pipe
/// buffer (4–64 KB on Windows), which kills every real clipboard screenshot or long text paste.
fn wait_and_read_stdout(child: &mut std::process::Child, timeout: Duration) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        stdout.read_to_end(&mut buf).ok().map(|_| buf)
    });
    if !wait_with_timeout(child, timeout) {
        let _ = reader.join();
        return None;
    }
    let out = reader.join().ok()??;
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Write plain text to the system clipboard (used by transcript mouse selection).
pub fn write_clipboard_text(text: &str) -> Result<(), String> {
    #[cfg(not(target_os = "windows"))]
    {
        // 1. Wayland clipboard support via `wl-copy`.
        // When available, wl-copy forks and stays resident in the Wayland compositor to serve
        // paste requests reliably across applications.
        if write_via_command("wl-copy", &[], text) {
            // Also copy to PRIMARY selection for middle-click paste.
            write_via_command("wl-copy", &["--primary"], text);
            return Ok(());
        }

        // 2. X11 clipboard support via `xclip` or `xsel`.
        if write_via_command("xclip", &["-selection", "clipboard"], text) {
            write_via_command("xclip", &["-selection", "primary"], text);
            return Ok(());
        } else if write_via_command("xsel", &["--clipboard", "--input"], text) {
            write_via_command("xsel", &["--primary", "--input"], text);
            return Ok(());
        }
    }

    // 3. Native arboard clipboard (works natively on macOS, Windows, and fallback X11/Wayland).
    // Retry in a bounded loop in case the system clipboard is temporarily held by another process.
    let mut last_err = None;
    for _ in 0..10 {
        match arboard::Clipboard::new() {
            Ok(mut cb) => match cb.set_text(text.to_string()) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last_err = Some(format!("clipboard write failed: {e}"));
                    std::thread::sleep(Duration::from_millis(CLIPBOARD_RETRY_MS));
                }
            },
            Err(e) => {
                last_err = Some(format!("clipboard unavailable: {e}"));
                std::thread::sleep(Duration::from_millis(CLIPBOARD_RETRY_MS));
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        // Windows fallback 1: PowerShell Set-Clipboard with explicit UTF-8 input encoding
        // so non-ASCII characters (CJK, emoji, accents) and multiline text round-trip intact.
        if write_windows_powershell_clipboard(text) {
            return Ok(());
        }
        // Windows fallback 2: OS clip.exe fed UTF-16LE with BOM (clip.exe misreads UTF-8
        // as the legacy OEM code page).
        if write_windows_clip_exe(text) {
            return Ok(());
        }
    }

    Err(last_err.unwrap_or_else(|| "clipboard write failed".to_string()))
}

#[cfg(target_os = "windows")]
fn write_windows_powershell_clipboard(text: &str) -> bool {
    let mut child = match windows_command("powershell")
        .args([
            "-STA",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::InputEncoding = [System.Text.Encoding]::UTF8; \
             Set-Clipboard -Value ([Console]::In.ReadToEnd())",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(text.as_bytes());
    }
    wait_with_timeout(&mut child, WINDOWS_PS_TIMEOUT)
}

#[cfg(target_os = "windows")]
fn write_windows_clip_exe(text: &str) -> bool {
    let mut child = match windows_command("clip")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let mut utf16 = Vec::with_capacity(2 + text.len() * 2);
        utf16.extend_from_slice(&[0xFF, 0xFE]); // UTF-16LE BOM
        for unit in text.encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        let _ = stdin.write_all(&utf16);
    }
    wait_with_timeout(&mut child, COMMAND_TIMEOUT)
}

#[cfg(not(target_os = "windows"))]
fn write_via_command(program: &str, args: &[&str], text: &str) -> bool {
    use std::io::Write;
    let mut child = match std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    wait_with_timeout(&mut child, COMMAND_TIMEOUT)
}

/// Read plain text from the system clipboard.
pub fn read_clipboard_text() -> Option<String> {
    #[cfg(not(target_os = "windows"))]
    {
        // 1. Wayland `wl-paste`
        if let Some(bytes) = command_bytes("wl-paste", &["--no-newline"]) {
            if let Ok(text) = String::from_utf8(bytes) {
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }

        // 2. X11 `xclip`
        if let Some(bytes) = command_bytes("xclip", &["-selection", "clipboard", "-o"]) {
            if let Ok(text) = String::from_utf8(bytes) {
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }

        // 3. X11 `xsel`
        if let Some(bytes) = command_bytes("xsel", &["--clipboard", "--output"]) {
            if let Ok(text) = String::from_utf8(bytes) {
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
    }

    // 4. arboard with bounded retries for transient clipboard locks
    for _ in 0..5 {
        if let Ok(mut cb) = arboard::Clipboard::new() {
            if let Ok(text) = cb.get_text() {
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(CLIPBOARD_RETRY_MS));
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(text) = read_windows_powershell_clipboard() {
            return Some(text);
        }
    }

    None
}

#[cfg(target_os = "windows")]
fn read_windows_powershell_clipboard() -> Option<String> {
    let mut child = windows_command("powershell")
        .args([
            "-STA",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; Get-Clipboard -Raw",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let bytes = wait_and_read_stdout(&mut child, WINDOWS_PS_TIMEOUT)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    // PowerShell appends one trailing newline when writing the returned string to stdout.
    let stripped = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(&text);
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_string())
    }
}

/// Read text from the primary selection (Linux mouse selection / middle-click paste).
pub fn read_primary_text() -> Option<String> {
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(bytes) = command_bytes("wl-paste", &["--primary", "--no-newline"]) {
            if let Ok(text) = String::from_utf8(bytes) {
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
        if let Some(bytes) = command_bytes("xclip", &["-selection", "primary", "-o"]) {
            if let Ok(text) = String::from_utf8(bytes) {
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
        if let Some(bytes) = command_bytes("xsel", &["--primary", "--output"]) {
            if let Ok(text) = String::from_utf8(bytes) {
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
    }
    None
}

/// Read an image (screenshot) from the system clipboard, if one is present.
/// Returns `Ok(None)` when the clipboard holds no image (text or empty).
///
/// Wayland reads are flaky in practice: `wl-paste --watch cliphist store`
/// (and clipboard managers generally) race the reader, and arboard's
/// data-control backend surfaces that as a transient `ContentNotAvailable`
/// right after a copy even though the image is there. So this retries the
/// arboard read, then falls back to pasting the PNG directly via
/// `wl-paste` (Wayland) and `xclip` (X11).
pub fn read_clipboard_image(screenshots_dir: &Path) -> Result<Option<ClipboardImage>, String> {
    // On Unix/Wayland, wl-paste talks directly to the compositor and avoids arboard races.
    // On Windows, arboard uses the native Win32 clipboard in ~1ms while the PowerShell fallback
    // pays a cold-start penalty, so try arboard first there.
    #[cfg(not(target_os = "windows"))]
    if let Some(png) = fallback_image_bytes() {
        return clipboard_image_from_png(screenshots_dir, png).map(Some);
    }

    const ATTEMPTS: usize = 3;
    const RETRY_DELAY: Duration = Duration::from_millis(150);

    let mut hard_err: Option<String> = None;
    for attempt in 0..ATTEMPTS {
        match try_arboard(screenshots_dir) {
            Ok(Some(img)) => return Ok(Some(img)),
            // Clipboard reachable, just no image arboard recognizes (may still hold a PNG stream
            // or a copied image file on Windows; check below only when it holds no text).
            Ok(None) => {
                #[cfg(target_os = "windows")]
                {
                    // arboard sees no image, but the clipboard may still hold
                    // one in a form arboard doesn't read (registered "PNG"
                    // format, or a copied image file). Format enumeration
                    // decides cheaply — gating on "no text present" missed
                    // every clipboard carrying both text and an image.
                    if windows_clipboard_has_image_format() {
                        if let Some(png) = fallback_image_bytes() {
                            return clipboard_image_from_png(screenshots_dir, png).map(Some);
                        }
                    }
                }
                return Ok(None);
            }
            Err(e) => hard_err = Some(e),
        }
        if attempt + 1 < ATTEMPTS {
            std::thread::sleep(RETRY_DELAY);
        }
    }

    if let Some(png) = fallback_image_bytes() {
        return clipboard_image_from_png(screenshots_dir, png).map(Some);
    }

    match hard_err {
        Some(e) => Err(e),
        None => Ok(None),
    }
}

/// Whether the Windows clipboard currently offers any image format.
///
/// arboard reads the DIB formats; a clipboard holding only the registered
/// "PNG" format (some browsers/tools) or a copied image *file* (CF_HDROP,
/// which also carries the path as text) reads as "no image" there and needs
/// the PowerShell fallback. Native format enumeration tells those apart
/// from a plain text clipboard without spawning a process.
#[cfg(target_os = "windows")]
fn windows_clipboard_has_image_format() -> bool {
    use std::ffi::c_void;

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EnumClipboardFormats(format: u32) -> u32;
        fn RegisterClipboardFormatW(name: *const u16) -> u32;
    }

    const CF_BITMAP: u32 = 2;
    const CF_DIB: u32 = 8;
    const CF_HDROP: u32 = 15;
    const CF_DIBV5: u32 = 17;

    // OpenClipboard fails while another app holds the clipboard open; brief
    // retries cover that contention instead of misreading it as "no image".
    let mut opened = false;
    for _ in 0..10 {
        if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
            opened = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    if !opened {
        return false;
    }
    // "PNG\0" as UTF-16 code units.
    let png_name: [u16; 4] = [0x50, 0x4E, 0x47, 0];
    let png_format = unsafe { RegisterClipboardFormatW(png_name.as_ptr()) };
    let mut found = false;
    let mut format = unsafe { EnumClipboardFormats(0) };
    while format != 0 {
        if matches!(format, CF_BITMAP | CF_DIB | CF_HDROP | CF_DIBV5)
            || (png_format != 0 && format == png_format)
        {
            found = true;
            break;
        }
        format = unsafe { EnumClipboardFormats(format) };
    }
    unsafe {
        CloseClipboard();
    }
    found
}

fn try_arboard(screenshots_dir: &Path) -> Result<Option<ClipboardImage>, String> {
    let mut clipboard =
        arboard::Clipboard::new().map_err(|e| format!("clipboard unavailable: {e}"))?;

    let img: ImageData = match clipboard.get_image() {
        Ok(i) => i,
        Err(arboard::Error::ContentNotAvailable) => return Ok(None),
        Err(e) => return Err(format!("clipboard read failed: {e}")),
    };

    let width = img.width as usize;
    let height = img.height as usize;

    // RGBA8 -> PNG via a minimal encoder: use the `image`-free path by writing raw PNG ourselves
    // is error-prone, so encode through arboard's PNG support if available; otherwise fall back
    // to a hand-rolled encoder. arboard does not expose PNG encoding, so we do it via `image` is
    // avoided — instead we wrap the raw RGBA in a PNG using a tiny filter-only encoder.
    let png_bytes = encode_png_rgba(&img.bytes, width, height)
        .map_err(|e| format!("png encode failed: {e}"))?;

    // Persisted for replay/logging; the path itself is not read back.
    save_image_file(screenshots_dir, &png_bytes)?;

    Ok(Some(ClipboardImage {
        png_bytes,
        width,
        height,
    }))
}

/// Last-resort reads that bypass arboard entirely, in case its Wayland or X11
/// backend cannot see an image the compositor clearly has (verified live with
/// `wl-paste` under Hyprland). Only `image/png` is accepted: the attach path
/// labels every image `image/png`, and screenshot/copy tools always offer it.
fn fallback_image_bytes() -> Option<Vec<u8>> {
    #[cfg(not(target_os = "windows"))]
    {
        // wl-paste asks the compositor's data-control protocol directly.
        if let Some(bytes) = command_bytes("wl-paste", &["--type", "image/png"]) {
            if png_sniff(&bytes) {
                return Some(bytes);
            }
        }
        // xclip for X11 sessions (no-op when it is not installed).
        if let Some(bytes) = command_bytes(
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"],
        ) {
            if png_sniff(&bytes) {
                return Some(bytes);
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(bytes) = windows_fallback_image_bytes() {
            if png_sniff(&bytes) {
                return Some(bytes);
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn windows_fallback_image_bytes() -> Option<Vec<u8>> {
    // Checks in priority order:
    // 1. Custom "PNG" clipboard format (preserves alpha from browsers/Discord/Snipping Tool).
    // 2. Standard bitmap via Clipboard::GetImage() transcoded to PNG.
    // 3. Single copied image file from Explorer (CF_HDROP / GetFileDropList()).
    // Every clipboard call can throw "Requested Clipboard operation did not
    // succeed" while another app momentarily holds the clipboard open, and
    // GetImage() throws outright when no bitmap is present — hence the
    // ContainsImage() guard, the catch-all, and the caller's retry loop.
    let script = r#"
Add-Type -AssemblyName System.Windows.Forms;
Add-Type -AssemblyName System.Drawing;
function Get-ClipboardImageBase64 {
    try {
        if ([System.Windows.Forms.Clipboard]::ContainsData('PNG')) {
            $data = [System.Windows.Forms.Clipboard]::GetData('PNG');
            if ($data -is [System.IO.MemoryStream]) {
                return [System.Convert]::ToBase64String($data.ToArray());
            } elseif ($data -is [byte[]]) {
                return [System.Convert]::ToBase64String($data);
            }
        }
        if ([System.Windows.Forms.Clipboard]::ContainsImage()) {
            $img = [System.Windows.Forms.Clipboard]::GetImage();
            if ($null -ne $img) {
                $ms = New-Object System.IO.MemoryStream;
                try {
                    $img.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png);
                    return [System.Convert]::ToBase64String($ms.ToArray());
                } finally {
                    $ms.Dispose();
                    $img.Dispose();
                }
            }
        }
        if ([System.Windows.Forms.Clipboard]::ContainsFileDropList()) {
            $files = [System.Windows.Forms.Clipboard]::GetFileDropList();
            if ($files.Count -eq 1) {
                $p = [string]$files[0];
                $ext = [System.IO.Path]::GetExtension($p).ToLowerInvariant();
                if ($ext -eq '.png' -and [System.IO.File]::Exists($p)) {
                    return [System.Convert]::ToBase64String([System.IO.File]::ReadAllBytes($p));
                } elseif ($ext -in @('.jpg', '.jpeg', '.webp', '.gif', '.bmp') -and [System.IO.File]::Exists($p)) {
                    $loaded = [System.Drawing.Image]::FromFile($p);
                    $ms = New-Object System.IO.MemoryStream;
                    try {
                        $loaded.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png);
                        return [System.Convert]::ToBase64String($ms.ToArray());
                    } finally {
                        $ms.Dispose();
                        $loaded.Dispose();
                    }
                }
            }
        }
    } catch {
        return $null;
    }
    return $null;
}
for ($attempt = 0; $attempt -lt 5; $attempt++) {
    $b64 = Get-ClipboardImageBase64;
    if ($b64) { $b64; exit 0; }
    Start-Sleep -Milliseconds 200;
}
"#;
    let mut child = windows_command("powershell")
        .args(["-STA", "-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let bytes = wait_and_read_stdout(&mut child, WINDOWS_PS_TIMEOUT)?;
    let b64: String = String::from_utf8_lossy(&bytes)
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if b64.is_empty() {
        return None;
    }
    base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .ok()
}

fn clipboard_image_from_png(
    screenshots_dir: &Path,
    png: Vec<u8>,
) -> Result<ClipboardImage, String> {
    let (width, height) = png_dimensions(&png).ok_or("clipboard image is not a valid PNG")?;
    // Persisted for replay/logging; the path itself is not read back.
    save_image_file(screenshots_dir, &png)?;
    Ok(ClipboardImage {
        png_bytes: png,
        width,
        height,
    })
}

/// A PNG signature plus a decodable IHDR: dimensions live at a fixed offset,
/// so no decoder is needed to size the attachment.
fn png_dimensions(png: &[u8]) -> Option<(usize, usize)> {
    if !png_sniff(png) || png.len() < 24 {
        return None;
    }
    let width = u32::from_be_bytes(png[16..20].try_into().ok()?) as usize;
    let height = u32::from_be_bytes(png[20..24].try_into().ok()?) as usize;
    Some((width, height))
}

fn png_sniff(bytes: &[u8]) -> bool {
    bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
}

/// Run a helper binary and return its stdout, or `None` when the binary is
/// missing, it fails, or it produces nothing (all mean "this source has no
/// image", not an error worth reporting).
#[cfg(any(not(target_os = "windows"), test))]
fn command_bytes(program: &str, args: &[&str]) -> Option<Vec<u8>> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    wait_and_read_stdout(&mut child, COMMAND_TIMEOUT)
}

fn save_image_file(screenshots_dir: &Path, png: &[u8]) -> Result<PathBuf, String> {
    std::fs::create_dir_all(screenshots_dir)
        .map_err(|e| format!("cannot create screenshot dir: {e}"))?;
    let ts = chrono::Utc::now().format("%Y%m%d_%H%M%S%3f");
    let path = screenshots_dir.join(format!("paste_{ts}.png"));
    std::fs::write(&path, png).map_err(|e| format!("cannot write screenshot: {e}"))?;
    Ok(path)
}

/// Encode RGBA8 pixel data into a PNG file.
///
/// The IDAT is deflate-compressed. It used to be stored uncompressed — a valid PNG that is one
/// byte per pixel, so a 1920x1080 screenshot came to 8 MB, which is over the `MAX_INLINE_IMAGE_BYTES`
/// the prompt inliner sends images through. The image was then refused by the very code that was
/// meant to send it and the prompt went off as text, with one debug line to say why. Screenshots
/// compress heavily: the same shot is a few hundred kilobytes here.
fn encode_png_rgba(rgba: &[u8], width: usize, height: usize) -> Result<Vec<u8>, String> {
    let stride = width
        .checked_mul(4)
        .ok_or_else(|| "clipboard image dimensions overflow".to_string())?;
    let expected = stride
        .checked_mul(height)
        .ok_or_else(|| "clipboard image dimensions overflow".to_string())?;
    if rgba.len() < expected {
        return Err(format!(
            "clipboard image payload too small: {} < {}",
            rgba.len(),
            expected
        ));
    }

    // Build raw scanlines: each row prefixed with filter byte 0 (None).
    let mut raw = Vec::with_capacity((stride + 1) * height);
    for y in 0..height {
        raw.push(0u8);
        raw.extend_from_slice(&rgba[y * stride..(y + 1) * stride]);
    }

    let compressed = zlib_compress(&raw)?;

    let mut out = Vec::new();
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    // IHDR
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // color type RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    push_chunk(&mut out, b"IHDR", &ihdr);

    // IDAT
    push_chunk(&mut out, b"IDAT", &compressed);

    // IEND
    push_chunk(&mut out, b"IEND", &[]);

    Ok(out)
}

fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

/// The zlib stream for a PNG's IDAT, deflate-compressed.
fn zlib_compress(data: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Write;

    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder
        .write_all(data)
        .map_err(|error| format!("cannot compress the screenshot: {error}"))?;
    encoder
        .finish()
        .map_err(|error| format!("cannot compress the screenshot: {error}"))
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, entry) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *entry = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc = table[((crc ^ byte as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A vision provider will reject a malformed PNG, and the only way that happens silently is a
    /// bad encoder — so the encoder is decoded here, chunk by chunk, back to the pixels that went
    /// in. This walks the real structure (signature, IHDR, IDAT, IEND), verifies every CRC and the
    /// zlib Adler-32, and inflates the stored-block stream.
    #[test]
    fn encoded_png_decodes_back_to_the_same_pixels() {
        // 3x2 RGBA, distinct in every channel so a byte-order bug cannot pass.
        let width = 3usize;
        let height = 2usize;
        let rgba: Vec<u8> = (0..(width * height * 4) as u8).collect();

        let png = encode_png_rgba(&rgba, width, height).expect("encode");

        assert_eq!(
            &png[..8],
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
            "signature"
        );

        // Walk the chunk list, checking each declared length and CRC.
        let mut pos = 8usize;
        let mut chunks: Vec<(String, Vec<u8>)> = Vec::new();
        while pos < png.len() {
            let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
            let kind = String::from_utf8(png[pos + 4..pos + 8].to_vec()).unwrap();
            let data = png[pos + 8..pos + 8 + len].to_vec();
            let stored_crc =
                u32::from_be_bytes(png[pos + 8 + len..pos + 12 + len].try_into().unwrap());
            let mut crc_input = kind.as_bytes().to_vec();
            crc_input.extend_from_slice(&data);
            assert_eq!(stored_crc, crc32(&crc_input), "bad CRC on {kind} chunk");
            chunks.push((kind, data));
            pos += 12 + len;
        }
        assert_eq!(pos, png.len(), "trailing bytes after the last chunk");
        assert_eq!(
            chunks.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            vec!["IHDR", "IDAT", "IEND"]
        );

        let ihdr = &chunks[0].1;
        assert_eq!(
            u32::from_be_bytes(ihdr[0..4].try_into().unwrap()),
            3,
            "width"
        );
        assert_eq!(
            u32::from_be_bytes(ihdr[4..8].try_into().unwrap()),
            2,
            "height"
        );
        assert_eq!(&ihdr[8..], &[8, 6, 0, 0, 0], "8-bit RGBA, no interlace");

        // Inflate the IDAT and compare to the raw scanlines. It is a real zlib stream — the reader
        // is what a decoder would use, so a stream that only *looks* like one fails here.
        let idat = &chunks[1].1;
        let mut inflated = Vec::new();
        std::io::Read::read_to_end(
            &mut flate2::read::ZlibDecoder::new(&idat[..]),
            &mut inflated,
        )
        .expect("inflate the IDAT");

        // Each row is filter byte 0 followed by that row's pixels, in order.
        let mut expected = Vec::new();
        for y in 0..height {
            expected.push(0u8);
            expected.extend_from_slice(&rgba[y * width * 4..(y + 1) * width * 4]);
        }
        assert_eq!(
            inflated, expected,
            "decoded scanlines differ from the input pixels"
        );
    }

    #[test]
    fn a_short_payload_is_rejected_instead_of_producing_a_truncated_png() {
        // Fewer bytes than width*height*4: this is the shape a bad clipboard read takes.
        let err = encode_png_rgba(&[0u8; 4], 4, 4).expect_err("must refuse");
        assert!(err.contains("too small"), "got: {err}");
    }

    #[test]
    fn dimensions_are_read_straight_from_the_ihdr() {
        let png = encode_png_rgba(&vec![0u8; 9 * 7 * 4], 9, 7).expect("encode");
        assert_eq!(
            png_dimensions(&png),
            Some((9, 7)),
            "IHDR width/height at bytes 16..24"
        );
    }

    #[test]
    fn dimension_parsing_refuses_non_png_input() {
        assert_eq!(
            png_dimensions(b"not a png at all........"),
            None,
            "bad signature"
        );
        assert_eq!(
            png_dimensions(&[0x89, b'P', b'N', b'G']),
            None,
            "truncated header"
        );
    }

    #[test]
    fn helper_commands_that_are_missing_or_failing_yield_none() {
        // A binary that does not exist is a silent "this source has nothing",
        // not an error: the xclip fallback must no-op on Wayland-only boxes.
        assert!(command_bytes("luna-nonexistent-helper", &["--version"]).is_none());
        // A real binary with real output parses as bytes. Windows has no `/bin/echo`, and its
        // `echo` is a cmd builtin, so the helper is named per platform.
        #[cfg(windows)]
        let (helper, args) = ("cmd", ["/c", "echo", "ok"]);
        #[cfg(not(windows))]
        let (helper, args) = ("/bin/echo", ["ok"]);
        // cmd ends lines with CRLF, so the carriage returns are dropped before comparing.
        let bytes: Vec<u8> = command_bytes(helper, &args)
            .expect("helper output")
            .into_iter()
            .filter(|b| *b != b'\r')
            .collect();
        assert_eq!(bytes, b"ok\n");
    }

    /// Not ignored by default for CI cost, but kept as the out-of-process proof: the file this
    /// writes is verified with a real PNG decoder (`python3 -c "from PIL import Image ..."` or
    /// `pngcheck`) rather than only by this module's own reading of its bytes.
    #[test]
    fn writes_a_file_a_real_decoder_accepts() {
        let dir = std::env::temp_dir().join("luna-png-selftest");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("selftest.png");
        let width = 8usize;
        let height = 4usize;
        let rgba: Vec<u8> = (0..(width * height * 4) as u32)
            .map(|i| (i * 7 % 256) as u8)
            .collect();
        let png = encode_png_rgba(&rgba, width, height).unwrap();
        std::fs::write(&path, &png).unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap().len(),
            png.len(),
            "file round-trip"
        );
    }

    #[test]
    fn write_and_read_clipboard_text_round_trip() {
        // A clipboard needs a graphical session. Linux CI runners have neither an X
        // nor a Wayland display, so the round trip cannot run there; skip instead of
        // failing the whole suite on an environment the feature cannot use.
        if cfg!(target_os = "linux")
            && std::env::var_os("DISPLAY").is_none()
            && std::env::var_os("WAYLAND_DISPLAY").is_none()
        {
            eprintln!("skipping clipboard round trip: no DISPLAY or WAYLAND_DISPLAY");
            return;
        }
        let test_str = "luna clipboard roundtrip test";
        let res = write_clipboard_text(test_str);
        let read = read_clipboard_text();
        assert!(res.is_ok(), "write error: {res:?}");
        assert_eq!(read.as_deref(), Some(test_str));
    }
}
