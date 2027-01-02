//! The smaller libraries: shlwapi's paths, version, oleaut32's strings,
//! dates as text, .ini files, the list of programs, and what is only
//! answered with "no".

use super::sync::{Object, handle, object};
use super::*;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// The name behind a number that programs may import a function by.
pub fn by_number(dll: &str, n: u32) -> Option<&'static str> {
    let d = dll.to_ascii_lowercase();
    let list: &[(u32, &str)] = match d.strip_suffix(".dll").unwrap_or(&d) {
        "comctl32" => &[
            (17, "InitCommonControls"),
            (380, "LoadIconMetric"),
            (381, "LoadIconWithScaleDown"),
            (410, "SetWindowSubclass"),
            (411, "GetWindowSubclass"),
            (412, "RemoveWindowSubclass"),
            (413, "DefSubclassProc"),
        ],
        "oleaut32" => &[
            (2, "SysAllocString"),
            (4, "SysAllocStringLen"),
            (6, "SysFreeString"),
            (7, "SysStringLen"),
            (8, "VariantInit"),
            (9, "VariantClear"),
            (10, "VariantCopy"),
            (149, "SysStringByteLen"),
            (150, "SysAllocStringByteLen"),
        ],
        "shell32" => &[(165, "SHCreateDirectory"), (680, "IsUserAnAdmin")],
        "ws2_32" | "wsock32" => &[
            (1, "accept"),
            (2, "bind"),
            (3, "closesocket"),
            (4, "connect"),
            (5, "getpeername"),
            (6, "getsockname"),
            (7, "getsockopt"),
            (8, "htonl"),
            (9, "htons"),
            (10, "ioctlsocket"),
            (11, "inet_addr"),
            (12, "inet_ntoa"),
            (13, "listen"),
            (14, "ntohl"),
            (15, "ntohs"),
            (16, "recv"),
            (17, "recvfrom"),
            (18, "select"),
            (19, "send"),
            (20, "sendto"),
            (21, "setsockopt"),
            (22, "shutdown"),
            (23, "socket"),
            (51, "gethostbyaddr"),
            (52, "gethostbyname"),
            (55, "getservbyname"),
            (56, "getservbyport"),
            (57, "gethostname"),
            (111, "WSAGetLastError"),
            (112, "WSASetLastError"),
            (115, "WSAStartup"),
            (116, "WSACleanup"),
            (151, "__WSAFDIsSet"),
        ],
        _ => &[],
    };
    let f = list.iter().find(|x| x.0 == n).map(|x| x.1);
    // (What is left of oleaut32 is about type libraries: there are none.)
    f.or((d.starts_with("oleaut32") && n > 30).then_some("LoadTypeLib"))
}

// Functions that take what they are given and always say the same. (The
// caller clears the arguments away, so they need not be named.)
unsafe extern "win64" fn no() -> u64 {
    set_error(120);
    0
}
unsafe extern "win64" fn zero() -> u64 {
    0
}
unsafe extern "win64" fn one() -> u64 {
    1
}
unsafe extern "win64" fn minus() -> i64 {
    -1
}
unsafe extern "win64" fn fails() -> i32 {
    0x8000_4005u32 as i32
}
unsafe extern "win64" fn unsupported() -> u32 {
    50
}

pub fn answers() -> Vec<(&'static str, usize)> {
    let mut v = Vec::new();
    let mut put =
        |f: usize, names: &'static str| v.extend(names.split_whitespace().map(|n| (n, f)));
    put(
        no as *const () as usize,
        "FindFirstStreamW FindNextStreamW DeviceIoControl OpenEventA OpenSemaphoreW OpenFileMappingW OpenProcess \
         ReadDirectoryChangesW CreateNamedPipeA ConnectNamedPipe DisconnectNamedPipe BackupRead BackupSeek \
         LsaAddAccountRights LookupAccountNameW LsaOpenPolicy LsaClose GetFileSecurityW SetFileSecurityW LookupPrivilegeValueA LookupPrivilegeValueW AdjustTokenPrivileges GetAce \
         GetAclInformation LookupAccountSidW ConvertSidToStringSidW CheckTokenMembership AllocateAndInitializeSid \
         CryptCreateHash CryptHashData CryptGetHashParam CryptDestroyHash RegisterDeviceNotificationW \
         UnregisterDeviceNotification CreateJobObjectA AssignProcessToJobObject TerminateJobObject SetVolumeLabelW \
         QueryDosDeviceW ReadProcessMemory WriteProcessMemory VirtualFreeEx OpenSCManagerW CloseServiceHandle \
         LockServiceDatabase UnlockServiceDatabase CreateProcessWithLogonW InternetOpenW InternetOpenUrlW \
         InternetReadFile InternetReadFileExA InternetCloseHandle InternetCrackUrlW DeleteUrlCacheEntryW \
         IsNetworkAlive IsDestinationReachableW GetFileVersionInfoExW SetFileInformationByHandleEx \
         GetApplicationRestartSettings ExitWindowsEx GetSecurityInfo CryptQueryObject CryptMsgGetParam CryptMsgClose \
         CertCloseStore CertFindCertificateInStore CertGetCertificateContextProperty CertGetNameStringW CertNameToStrW \
         CreateActCtxW ActivateActCtx DeactivateActCtx FindActCtxSectionStringW QueryActCtxW ReleaseActCtx \
         ShellExecuteExA OpenPrinterW ClosePrinter GetPrinterW EnumPrintersW DebugBreakProcess GenerateConsoleCtrlEvent \
         GetThemeSysFont SymInitialize SymCleanup MiniDumpWriteDump SymFromAddr StackWalk64 GetProcessImageFileNameW",
    );
    put(
        zero as *const () as usize,
        "RegisterDragDrop RevokeDragDrop ReleaseStgMedium OleFlushClipboard OleSetClipboard DragQueryFileW \
         DragQueryFileA DragFinish DragQueryPoint RegisterApplicationRestart UnregisterApplicationRestart NotifyWinEvent \
         SetClipboardViewer AddClipboardFormatListener RemoveClipboardFormatListener SendInput mouse_event keybd_event \
         BlockInput GetUpdateRgn GetClipRgn GetLargePageMinimum SetFileApisToOEM SetProcessAffinityMask \
         ImmGetContext ImmReleaseContext ImmGetDefaultIMEWnd ImmAssociateContext ImmAssociateContextEx \
         ImmSetCompositionWindow ImmSetCompositionFontW ImmSetCompositionFontA ImmSetCompositionStringW \
         ImmSetCandidateWindow ImmGetCompositionStringW ImmGetCompositionStringA ImmNotifyIME ImmEscapeW \
         ImmGetOpenStatus ImmSetOpenStatus ImmGetConversionStatus ImmSetConversionStatus ImmIsIME ImmGetVirtualKey \
         ImmLockIMC ImmUnlockIMC ImmDestroyContext ImmCreateContext ImmDisableIME EnableThemeDialogTexture \
         BufferedPaintInit BufferedPaintUnInit BufferedPaintRenderAnimation BeginBufferedAnimation EndBufferedAnimation \
         BufferedPaintStopAllAnimations BeginBufferedPaint EndBufferedPaint SetThemeAppProperties GetThemeSysColor \
         IsThemeDialogTextureEnabled FreeSid Shell_NotifyIconW Shell_NotifyIconA CancelIo SetErrorInfo \
         NetApiBufferFree SHChangeNotify SHAutoComplete SetCurrentProcessExplicitAppUserModelID DwmInvalidateIconicBitmaps \
         DwmSetIconicThumbnail DwmSetIconicLivePreviewBitmap CoRegisterClassObject CoRevokeClassObject \
         CoInitializeSecurity CoFreeUnusedLibraries SHFreeNameMappings ChangeClipboardChain OleIsCurrentClipboard \
         ImageList_EndDrag ImageList_DragLeave ImageList_DragMove ImageList_DragEnter ImageList_DragShowNolock \
         ImageList_BeginDrag joyGetNumDevs joyGetDevCapsW joyGetPosEx mciSendStringA mciSendStringW mciGetDeviceIDA \
         EndDoc StartPage EndPage SetAbortProc AbortDoc GetSystemPaletteEntries PrintWindow GetComboBoxInfo \
         QueueUserAPC SetBitmapDimensionEx GetCursorInfo GetGUIThreadInfo gethostbyaddr getservbyname getservbyport \
         HeapQueryInformation _callnewh _register_thread_local_exe_atexit_callback GetLayeredWindowAttributes EnumClipboardFormats GetClipboardFormatNameW EnumResourceNamesW K32GetModuleFileNameExW IsUserAnAdmin",
    );
    put(
        one as *const () as usize,
        "ChangeWindowMessageFilter ChangeWindowMessageFilterEx SHEmptyRecycleBinW ActivateKeyboardLayout",
    );
    put(
        minus as *const () as usize,
        "StartDocW StartDocA WinVerifyTrust WinVerifyTrustEx",
    );
    put(
        fails as *const () as usize,
        "SHCreateItemFromParsingName SHGetDesktopFolder SHParseDisplayName SHBindToParent \
         SHGetKnownFolderIDList SHCreateItemFromIDList SHGetIDListFromObject \
         SHCreateShellItemArrayFromIDLists CLSIDFromProgID CoGetObject CoGetClassObject OleGetClipboard DoDragDrop \
         StgCreateStorageEx CreateStreamOnHGlobal OleDuplicateData DrawThemeBackground DrawThemeBackgroundEx \
         DrawThemeParentBackground DrawThemeText DrawThemeTextEx GetThemePartSize GetThemeFont GetThemeColor \
         GetThemeInt GetThemeMetric GetThemeMargins GetThemeBackgroundContentRect GetThemeBackgroundExtent \
         GetThemeTransitionDuration GetThemeSysInt GetCurrentThemeName DwmGetWindowAttribute DwmGetColorizationColor \
         AssocQueryStringW URLDownloadToFileW LoadIconMetric CreateDispTypeInfo LoadTypeLib \
         DwmRegisterThumbnail DwmEnableBlurBehindWindow",
    );
    put(
        unsupported as *const () as usize,
        "GetNamedSecurityInfoW SetNamedSecurityInfoW SetSecurityInfo NetUserEnum WNetGetUniversalNameW \
         WNetGetConnectionW WNetOpenEnumW GetAdaptersAddresses GetAdaptersInfo RegConnectRegistryW \
         RegNotifyChangeKeyValue",
    );
    v
}

unsafe fn text(p: *const u16) -> String {
    if p.is_null() { String::new() } else { wide(p) }
}

/// Puts a string where the function's own argument was.
unsafe fn back(p: *mut u16, s: &str) -> Bool {
    if s.encode_utf16().count() >= 260 {
        return 0;
    }
    put_wide(s, p, 260);
    1
}

/// Where a path's root ends: after `C:\`, `\\server\share`, or `\`.
fn root(s: &str) -> usize {
    let b = s.as_bytes();
    match b {
        [_, b':', b'\\' | b'/', ..] => 3,
        [_, b':', ..] => 2,
        [b'\\', b'\\', ..] => {
            let mut it = s[2..].match_indices('\\').map(|x| x.0 + 2);
            it.next();
            it.next().unwrap_or(s.len())
        }
        [b'\\' | b'/', ..] => 1,
        _ => 0,
    }
}

/// A path without its `.` and `..` parts.
fn plain(s: &str) -> String {
    let r = root(s);
    let mut v: Vec<&str> = Vec::new();
    for p in s[r..].split(['\\', '/']) {
        match p {
            "" | "." => {}
            ".." => _ = v.pop(),
            p => v.push(p),
        }
    }
    let end = if s.ends_with('\\') && !v.is_empty() {
        "\\"
    } else {
        ""
    };
    format!("{}{}{end}", s[..r].replace('/', "\\"), v.join("\\"))
}

fn join(a: &str, b: &str) -> String {
    match () {
        _ if b.is_empty() => plain(a),
        _ if root(b) >= 2 => plain(b),
        _ if root(b) == 1 => plain(&format!("{}{b}", &a[..root(a).min(2)])),
        _ if a.is_empty() || a.ends_with('\\') => plain(&format!("{a}{b}")),
        _ => plain(&format!("{a}\\{b}")),
    }
}

fn extension(s: &str) -> usize {
    let name = s.rfind(['\\', '/']).map_or(0, |i| i + 1);
    s[name..].rfind('.').map_or(s.len(), |i| name + i)
}

/// Compares names as people do: "file9" before "file10".
pub fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let number = |i: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut v = 0u64;
                    while let Some(d) = i.peek().and_then(|c| c.to_digit(10)) {
                        v = v.saturating_mul(10).saturating_add(d as u64);
                        i.next();
                    }
                    v
                };
                let o = number(&mut a).cmp(&number(&mut b));
                if o.is_ne() {
                    return o;
                }
            }
            (Some(x), Some(y)) => {
                let o = x.to_lowercase().cmp(y.to_lowercase());
                if o.is_ne() {
                    return o;
                }
                a.next();
                b.next();
            }
            (x, y) => return x.is_some().cmp(&y.is_some()),
        }
    }
}

/// Red, green, blue to hue, light, saturation, of 240, and back.
fn to_hls(c: u32) -> [i32; 3] {
    let [r, g, b] = [c & 255, c >> 8 & 255, c >> 16 & 255].map(|v| v as f64 / 255.0);
    let (most, least) = (r.max(g).max(b), r.min(g).min(b));
    let (l, d) = ((most + least) / 2.0, most - least);
    if d == 0.0 {
        return [160, (l * 240.0).round() as i32, 0];
    }
    let s = if l <= 0.5 {
        d / (most + least)
    } else {
        d / (2.0 - most - least)
    };
    let h = match () {
        _ if most == r => ((g - b) / d).rem_euclid(6.0),
        _ if most == g => (b - r) / d + 2.0,
        _ => (r - g) / d + 4.0,
    };
    [h * 40.0, l * 240.0, s * 240.0].map(|v| v.round() as i32)
}

fn from_hls(h: i32, l: i32, s: i32) -> u32 {
    let (h, l, s) = (h as f64 / 40.0, l as f64 / 240.0, s as f64 / 240.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let one = |n: f64| {
        let k = (n + h).rem_euclid(6.0);
        let v = (k.min(4.0 - k)).clamp(0.0, 1.0);
        ((l - c / 2.0 + c * v) * 255.0).round().clamp(0.0, 255.0) as u32
    };
    one(2.0) | one(0.0) << 8 | one(4.0) << 16
}

/// A date or time in a format like "dd.MM.yyyy" or "HH:mm:ss".
fn stamp(t: [u16; 8], f: &str) -> String {
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let c: Vec<char> = f.chars().collect();
    let (mut out, mut i) = (String::new(), 0);
    while i < c.len() {
        let k = c[i];
        if k == '\'' {
            i += 1;
            while i < c.len() && (c[i] != '\'' || c.get(i + 1) == Some(&'\'')) {
                i += (c[i] == '\'') as usize;
                out.push(c[i]);
                i += 1;
            }
            i += 1;
            continue;
        }
        let n = c[i..].iter().take_while(|&&x| x == k).count();
        let hour = (t[4] + 11) % 12 + 1;
        let day = DAYS[t[2] as usize % 7];
        let month = MONTHS[(t[1] as usize).clamp(1, 12) - 1];
        let number = |v: u16| {
            if n > 1 {
                format!("{v:02}")
            } else {
                v.to_string()
            }
        };
        out += &match (k, n) {
            ('d', 1 | 2) => number(t[3]),
            ('d', 3) => day[..3].into(),
            ('d', _) => day.into(),
            ('M', 1 | 2) => number(t[1]),
            ('M', 3) => month[..3].into(),
            ('M', _) => month.into(),
            ('y', 1 | 2) => number(t[0] % 100),
            ('y', _) => t[0].to_string(),
            ('H', _) => number(t[4]),
            ('h', _) => number(hour),
            ('m', _) => number(t[5]),
            ('s', _) => number(t[6]),
            ('t', _) => ["AM", "PM"][(t[4] >= 12) as usize][..n.min(2)].into(),
            ('g', _) => String::new(),
            _ => k.to_string().repeat(n),
        };
        i += n;
    }
    out
}

unsafe fn date(t: *const [u16; 8], f: String, to: *mut u16, room: i32) -> i32 {
    let mut now = [0u16; 8];
    if t.is_null() {
        kernel::GetLocalTime(&mut now);
    } else {
        now = *t;
    }
    let s = utf16(&stamp(now, &f));
    if room == 0 {
        return s.len() as i32;
    }
    if s.len() > room as usize {
        set_error(122);
        return 0;
    }
    std::ptr::copy_nonoverlapping(s.as_ptr(), to, s.len());
    s.len() as i32
}

fn date_format(f: *const u16, flags: u32) -> String {
    match () {
        _ if !f.is_null() => unsafe { wide(f) },
        _ if flags & 2 != 0 => "dddd, MMMM d, yyyy".into(),
        _ => "yyyy-MM-dd".into(),
    }
}

fn time_format(f: *const u16, flags: u32) -> String {
    match () {
        _ if !f.is_null() => unsafe { wide(f) },
        _ if flags & 1 != 0 => "HH".into(),
        _ if flags & 2 != 0 => "HH:mm".into(),
        _ => "HH:mm:ss".into(),
    }
}

/// The value of `name` under `[part]` in an .ini file's text.
fn ini<'a>(t: &'a str, part: &str) -> impl Iterator<Item = (&'a str, &'a str)> {
    let head = format!("[{part}]");
    let mut on = false;
    t.lines().filter_map(move |l| {
        let l = l.trim().trim_start_matches('\u{feff}');
        if l.starts_with('[') {
            on = l.eq_ignore_ascii_case(&head);
            return None;
        }
        let (k, v) = l.split_once('=')?;
        let v = v.trim();
        let v = v
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(v);
        (on && !l.starts_with(';')).then_some((k.trim(), v))
    })
}

unsafe fn ini_text(file: *const u16) -> String {
    let b = std::fs::read(to_path(&text(file))).unwrap_or_default();
    match b.as_slice() {
        [0xff, 0xfe, b @ ..] => {
            let w: Vec<u16> = b
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&w)
        }
        b => String::from_utf8_lossy(b).into_owned(),
    }
}

/// Puts strings one after another, with an empty one at the end.
unsafe fn put_list(v: Vec<String>, to: *mut u16, room: u32) -> u32 {
    let mut all: Vec<u16> = v.iter().flat_map(|s| utf16(s)).collect();
    if room < 2 {
        return 0;
    }
    all.truncate(room as usize - 2);
    std::ptr::copy_nonoverlapping(all.as_ptr(), to, all.len());
    *to.add(all.len()) = 0;
    *to.add(all.len() + 1) = 0;
    all.len() as u32
}

/// A program's version: the numbers and names it carries.
unsafe fn version(file: *const u16) -> Option<Vec<u8>> {
    // (Only of what is loaded: nothing here asks for another's.)
    let image = pe::at_path(&to_path(&text(file)))?;
    let (at, n) = pe::resource(image, 16, 1)?;
    Some(std::slice::from_raw_parts(at as *const u8, n as usize).to_vec())
}

/// One part of a version: its length, value and where what is in it begins.
fn piece(b: &[u8], at: usize) -> Option<(usize, String, usize, usize, usize)> {
    let w = |i: usize| Some(u16::from_le_bytes([*b.get(i)?, *b.get(i + 1)?]) as usize);
    let (len, n, kind) = (w(at)?, w(at + 2)?, w(at + 4)?);
    let name: Vec<u16> = (0..)
        .map_while(|i| w(at + 6 + 2 * i).filter(|&c| c != 0))
        .map(|c| c as u16)
        .collect();
    let value = (at + 6 + 2 * (name.len() + 1) + 3) & !3;
    let size = if kind == 1 { 2 * n } else { n };
    Some((
        len,
        String::from_utf16_lossy(&name),
        value,
        n,
        (value + size + 3) & !3,
    ))
}

/// The heads of the strings COM gives: a length, then the text.
unsafe fn bstr(p: *const u8, n: usize) -> u64 {
    let b = kernel::heap(0, n + 8, true);
    *(b as *mut u32) = n as u32;
    if !p.is_null() {
        std::ptr::copy_nonoverlapping(p, (b + 4) as *mut u8, n);
    }
    b + 4
}

/// The programs that run, for the ones that list them.
fn programs() -> Vec<(u32, u32, String)> {
    let dir = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    dir.filter_map(|e| {
        let id: u32 = e.file_name().to_str()?.parse().ok()?;
        let s = std::fs::read_to_string(e.path().join("stat")).ok()?;
        let (name, rest) = s.split_once('(')?.1.rsplit_once(')')?;
        Some((id, rest.split(' ').nth(2)?.parse().ok()?, name.to_string()))
    })
    .collect()
}

unsafe fn next_program(h: u64, p: *mut u8, wide_: bool) -> Bool {
    let Some(Object::Key(k)) = object(h) else {
        return 0;
    };
    let Some(list) = PROGRAMS
        .lock()
        .ok()
        .and_then(|mut l| l.get_mut(&*k).and_then(|l| l.pop()))
    else {
        set_error(18);
        return 0;
    };
    *(p.add(8) as *mut u32) = list.0;
    *(p.add(28) as *mut u32) = 1;
    *(p.add(32) as *mut u32) = list.1;
    if wide_ {
        put_wide(&list.2, p.add(44) as _, 260);
    } else {
        put_bytes(list.2.as_bytes(), p.add(44), 260);
    }
    1
}

type Programs = BTreeMap<String, Vec<(u32, u32, String)>>;
static PROGRAMS: Mutex<Programs> = Mutex::new(BTreeMap::new());

/// Every file or folder of a list that ends with an empty name.
unsafe fn listed(mut p: *const u16) -> Vec<PathBuf> {
    let mut v = Vec::new();
    while !p.is_null() && *p != 0 {
        let s = wide(p);
        p = p.add(s.encode_utf16().count() + 1);
        v.push(to_path(&s));
    }
    v
}

fn copy_all(from: &Path, to: &Path) -> std::io::Result<()> {
    if !from.is_dir() {
        return std::fs::copy(from, to).map(|_| ());
    }
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        copy_all(&e.path(), &to.join(e.file_name()))?;
    }
    Ok(())
}

api! { table;
    fn PathCombineW(to: *mut u16, a: *const u16, b: *const u16) -> *mut u16 {
        let s = join(&text(a), &text(b));
        if back(to, &s) != 0 { to } else { std::ptr::null_mut() }
    }
    fn PathAppendW(p: *mut u16, b: *const u16) -> Bool { let b = text(b); back(p, &join(&text(p), b.trim_start_matches('\\'))) }
    fn PathCanonicalizeW(to: *mut u16, p: *const u16) -> Bool { back(to, &plain(&text(p))) }
    fn PathAddBackslashW(p: *mut u16) -> *mut u16 {
        let mut s = text(p);
        if !s.is_empty() && !s.ends_with('\\') { s.push('\\'); }
        if back(p, &s) == 0 { return std::ptr::null_mut(); }
        p.add(s.encode_utf16().count())
    }
    fn PathRemoveBackslashW(p: *mut u16) -> *mut u16 {
        let s = text(p);
        let n = s.encode_utf16().count();
        if s.ends_with('\\') && s.len() > root(&s) { *p.add(n - 1) = 0; }
        p.add(n.saturating_sub(1))
    }
    fn PathRemoveFileSpecW(p: *mut u16) -> Bool {
        let s = text(p);
        let r = root(&s);
        let at = s[r..].rfind(['\\', '/']).map_or(r, |i| r + i);
        if at == s.len() { return 0; }
        back(p, &s[..at])
    }
    fn PathStripPathW(p: *mut u16) { let s = text(p); if let Some(i) = s.rfind(['\\', '/']).filter(|i| i + 1 < s.len()) { back(p, &s[i + 1..]); } }
    fn PathStripToRootW(p: *mut u16) -> Bool { let s = text(p); let r = root(&s); back(p, &s[..r]); (r > 0) as Bool }
    fn PathRemoveExtensionW(p: *mut u16) { let s = text(p); back(p, &s[..extension(&s)]); }
    fn PathAddExtensionW(p: *mut u16, e: *const u16) -> Bool {
        let s = text(p);
        if extension(&s) < s.len() { return 0; }
        let e = if e.is_null() { ".exe".into() } else { wide(e) };
        back(p, &(s + &e))
    }
    fn PathRenameExtensionW(p: *mut u16, e: *const u16) -> Bool { let s = text(p); back(p, &format!("{}{}", &s[..extension(&s)], text(e))) }
    fn PathRemoveBlanksW(p: *mut u16) { back(p, text(p).trim_matches(' ')); }
    fn PathUnquoteSpacesW(p: *mut u16) -> Bool { let s = text(p); match s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) { Some(s) => back(p, s), None => 0 } }
    fn PathQuoteSpacesW(p: *mut u16) -> Bool { let s = text(p); if s.contains(' ') { back(p, &format!("\"{s}\"")) } else { 0 } }
    fn PathIsRelativeW(p: *const u16) -> Bool { (root(&text(p)) == 0) as Bool }
    fn PathIsRootW(p: *const u16) -> Bool { let s = text(p); (!s.is_empty() && root(&s) == s.len()) as Bool }
    fn PathIsUNCW(p: *const u16) -> Bool { text(p).starts_with("\\\\") as Bool }
    fn PathIsNetworkPathW(p: *const u16) -> Bool { text(p).starts_with("\\\\") as Bool }
    fn PathIsURLW(p: *const u16) -> Bool { text(p).split_once("://").is_some_and(|s| s.0.len() > 1 && s.0.bytes().all(|b| b.is_ascii_alphanumeric())) as Bool }
    fn PathIsSameRootW(a: *const u16, b: *const u16) -> Bool { let (a, b) = (text(a), text(b)); (root(&a) > 0 && a[..root(&a)].eq_ignore_ascii_case(&b[..root(&b)])) as Bool }
    fn PathGetDriveNumberW(p: *const u16) -> i32 { match text(p).as_bytes() { [d, b':', ..] if d.is_ascii_alphabetic() => (d.to_ascii_lowercase() - b'a') as i32, _ => -1 } }
    fn PathMatchSpecW(p: *const u16, s: *const u16) -> Bool { let n = text(p); text(s).split(';').any(|s| kernel::matches(s.trim(), &n)) as Bool }
    fn PathCompactPathExW(to: *mut u16, p: *const u16, room: u32, _f: u32) -> Bool {
        let c: Vec<char> = text(p).chars().collect();
        let room = room as usize;
        let s = if c.len() < room || room < 8 { c.iter().take(room.max(1) - 1).collect() } else {
            let end: String = c[c.len() - (room - 4) / 2..].iter().collect();
            let from: String = c[..room - 4 - (room - 4) / 2].iter().collect();
            format!("{from}...{end}")
        };
        put_wide(&s, to, room);
        1
    }
    fn SHCreateDirectory(_h: u64, p: *const u16) -> i32 { if std::fs::create_dir_all(to_path(&text(p))).is_ok() { 0 } else { 3 } }
    fn SHCreateDirectoryExW(h: u64, p: *const u16, _s: u64) -> i32 { SHCreateDirectory(h, p) }
    fn StrCmpW(a: *const u16, b: *const u16) -> i32 { text(a).cmp(&text(b)) as i32 }
    fn StrCmpIW(a: *const u16, b: *const u16) -> i32 { text(a).to_lowercase().cmp(&text(b).to_lowercase()) as i32 }
    fn StrCmpNW(a: *const u16, b: *const u16, n: i32) -> i32 { let c = |s: String| s.chars().take(n.max(0) as usize).collect::<String>(); c(text(a)).cmp(&c(text(b))) as i32 }
    fn StrCmpNIW(a: *const u16, b: *const u16, n: i32) -> i32 { let c = |s: String| s.to_lowercase().chars().take(n.max(0) as usize).collect::<String>(); c(text(a)).cmp(&c(text(b))) as i32 }
    fn StrCmpLogicalW(a: *const u16, b: *const u16) -> i32 { natural(&text(a), &text(b)) as i32 }
    fn StrChrW(p: *const u16, c: u16) -> *const u16 { let mut p = p; while *p != 0 { if *p == c { return p; } p = p.add(1); } std::ptr::null() }
    fn StrRChrW(p: *const u16, end: *const u16, c: u16) -> *const u16 { let (mut p, mut r) = (p, std::ptr::null()); while *p != 0 && p != end { if *p == c { r = p; } p = p.add(1); } r }
    fn StrStrW(a: *const u16, b: *const u16) -> *const u16 { let (s, w) = (text(a), text(b)); s.find(&w).map_or(std::ptr::null(), |i| a.add(s[..i].encode_utf16().count())) }
    fn StrStrIW(a: *const u16, b: *const u16) -> *const u16 { let (s, w) = (text(a).to_lowercase(), text(b).to_lowercase()); s.find(&w).map_or(std::ptr::null(), |i| a.add(s[..i].encode_utf16().count())) }
    fn StrToIntW(p: *const u16) -> i32 { printf::integer(text(p).trim_start().as_bytes(), 10).0 as i32 }
    fn StrFormatByteSizeW(n: i64, to: *mut u16, room: u32) -> *mut u16 {
        let mut v = n as f64;
        let mut u = 0;
        while v >= 1024.0 && u < 5 { v /= 1024.0; u += 1; }
        let s = if u == 0 { format!("{n} bytes") } else { format!("{v:.*} {}", if v < 10.0 { 2 } else if v < 100.0 { 1 } else { 0 }, ["", "KB", "MB", "GB", "TB", "PB"][u]) };
        cut_wide(&s, to, room as usize);
        to
    }
    fn ColorRGBToHLS(c: u32, h: *mut u16, l: *mut u16, s: *mut u16) { let v = to_hls(c); (*h, *l, *s) = (v[0] as u16, v[1] as u16, v[2] as u16); }
    fn ColorHLSToRGB(h: u16, l: u16, s: u16) -> u32 { from_hls(h as i32, l as i32, s as i32) }
    fn ColorAdjustLuma(c: u32, n: i32, scale: Bool) -> u32 {
        let [h, l, s] = to_hls(c);
        let l = if scale == 0 { l + n * 240 / 1000 } else if n >= 0 { l + (240 - l) * n / 1000 } else { l + l * n / 1000 };
        from_hls(h, l.clamp(0, 240), s)
    }
    fn SHDeleteKeyW(h: u64, sub: *const u16) -> i32 { advapi::RegDeleteTreeW(h, sub) }

    fn SHGetFileInfoW(_p: *const u16, _a: u32, _to: u64, _n: u32, _f: u32) -> u64 { 0 }
    fn ShellExecuteExW(p: *mut u8) -> Bool {
        let q = |o: usize| *(p.add(o) as *const u64);
        let r = advapi::ShellExecuteW(q(8), q(16), q(24) as _, q(32), q(40), 1);
        *(p.add(56) as *mut u64) = r;
        (r > 32) as Bool
    }
    // SHFILEOPSTRUCT: window, what to do, from, to, flags.
    fn SHFileOperationW(p: *mut u8) -> i32 {
        let what = *(p.add(8) as *const u32);
        let from = listed(*(p.add(16) as *const u64) as _);
        let to = listed(*(p.add(24) as *const u64) as _);
        let flags = *(p.add(32) as *const u16);
        *(p.add(36) as *mut Bool) = 0;
        for (i, f) in from.iter().enumerate() {
            let t = if flags & 1 != 0 { to.get(i) } else { to.first() };
            let t = t.map(|t| match f.file_name() { Some(n) if t.is_dir() => t.join(n), _ => t.clone() });
            let r = match (what, t) {
                (3, _) if f.is_dir() && !f.is_symlink() => std::fs::remove_dir_all(f),
                (3, _) => std::fs::remove_file(f),
                (2, Some(t)) => copy_all(f, &t),
                (1 | 4, Some(t)) => std::fs::rename(f, &t),
                _ => return 0x57,
            };
            if r.is_err() { return 2; }
        }
        0
    }

    fn GetFileVersionInfoSizeW(f: *const u16, z: *mut u32) -> u32 { if !z.is_null() { *z = 0; } match version(f) { Some(v) => v.len() as u32, None => { set_error(1812); 0 } } }
    fn GetFileVersionInfoSizeExW(_g: u32, f: *const u16, z: *mut u32) -> u32 { GetFileVersionInfoSizeW(f, z) }
    fn GetFileVersionInfoW(f: *const u16, _z: u32, room: u32, to: *mut u8) -> Bool {
        let Some(v) = version(f) else { set_error(1812); return 0 };
        let n = v.len().min(room as usize);
        std::ptr::copy_nonoverlapping(v.as_ptr(), to, n);
        1
    }
    fn VerQueryValueW(b: *const u8, what: *const u16, to: *mut u64, n: *mut u32) -> Bool {
        let all = std::slice::from_raw_parts(b, *(b as *const u16) as usize);
        let mut at = 0;
        let Some(mut now) = piece(all, 0) else { return 0 };
        for want in text(what).split('\\').filter(|s| !s.is_empty()) {
            let end = at + now.0;
            at = now.4;
            loop {
                let Some(p) = piece(all, at).filter(|p| p.0 > 0 && at < end) else { set_error(1813); return 0 };
                if p.1.eq_ignore_ascii_case(want) { now = p; break; }
                at = (at + p.0 + 3) & !3;
            }
        }
        *to = b.add(now.2) as u64;
        if !n.is_null() { *n = now.3 as u32; }
        1
    }

    fn SysAllocString(p: *const u16) -> u64 { if p.is_null() { 0 } else { bstr(p as _, 2 * (utf16(&wide(p)).len() - 1)) } }
    fn SysAllocStringLen(p: *const u16, n: u32) -> u64 { bstr(p as _, 2 * n as usize) }
    fn SysAllocStringByteLen(p: *const u8, n: u32) -> u64 { bstr(p, n as usize) }
    fn SysFreeString(p: u64) { if p != 0 { kernel::heap_free(p - 4) } }
    fn SysStringLen(p: u64) -> u32 { if p == 0 { 0 } else { *((p - 4) as *const u32) / 2 } }
    fn SysStringByteLen(p: u64) -> u32 { if p == 0 { 0 } else { *((p - 4) as *const u32) } }
    fn VariantInit(v: *mut [u64; 3]) { *v = [0; 3]; }
    fn VariantClear(v: *mut [u64; 3]) -> i32 { if (*v)[0] as u16 == 8 { SysFreeString((*v)[1]); } *v = [0; 3]; 0 }
    fn VariantCopy(to: *mut [u64; 3], v: *const [u64; 3]) -> i32 {
        VariantClear(to);
        *to = *v;
        if (*v)[0] as u16 == 8 && (*v)[1] != 0 { (*to)[1] = bstr((*v)[1] as _, SysStringByteLen((*v)[1]) as usize); }
        0
    }
    fn CoCreateGuid(to: *mut [u8; 16]) -> i32 { advapi::ProcessPrng(to as _, 16); (*to)[7] = (*to)[7] & 15 | 0x40; (*to)[8] = (*to)[8] & 0x3f | 0x80; 0 }
    fn StringFromGUID2(g: *const u8, to: *mut u16, room: i32) -> i32 {
        let b = std::slice::from_raw_parts(g, 16);
        let s = format!("{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{}}}", *(g as *const u32), *(g.add(4) as *const u16), *(g.add(6) as *const u16), b[8], b[9], b[10..].iter().map(|b| format!("{b:02X}")).collect::<String>());
        if room < 39 { return 0; }
        put_wide(&s, to, 39);
        39
    }
    fn StringFromCLSID(g: *const u8, to: *mut u64) -> i32 { *to = kernel::heap(0, 80, true); StringFromGUID2(g, *to as _, 39); 0 }
    fn CLSIDFromString(p: *const u16, to: *mut u8) -> i32 {
        let s: String = text(p).chars().filter(|c| c.is_ascii_hexdigit()).collect();
        if s.len() != 32 { return 0x8004_01f3u32 as i32; }
        for (i, k) in [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15].into_iter().enumerate() {
            *to.add(k) = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap_or(0);
        }
        0
    }
    fn PropVariantClear(p: *mut [u64; 3]) -> i32 { *p = [0; 3]; 0 }

    fn GetDateFormatW(_l: u32, f: u32, t: *const [u16; 8], p: *const u16, to: *mut u16, n: i32) -> i32 { date(t, date_format(p, f), to, n) }
    fn GetDateFormatEx(_l: u64, f: u32, t: *const [u16; 8], p: *const u16, to: *mut u16, n: i32, _c: u64) -> i32 { date(t, date_format(p, f), to, n) }
    fn GetTimeFormatW(_l: u32, f: u32, t: *const [u16; 8], p: *const u16, to: *mut u16, n: i32) -> i32 { date(t, time_format(p, f), to, n) }
    fn GetTimeFormatEx(_l: u64, f: u32, t: *const [u16; 8], p: *const u16, to: *mut u16, n: i32) -> i32 { date(t, time_format(p, f), to, n) }
    fn GetLocaleInfoA(l: u32, k: u32, to: *mut u8, n: i32) -> i32 {
        let mut b = [0u16; 128];
        if nls::GetLocaleInfoW(l, k, b.as_mut_ptr(), 128) == 0 { return 0; }
        let s = wide(b.as_ptr());
        if n > 0 { put_bytes(s.as_bytes(), to, n as usize); }
        s.len() as i32 + 1
    }
    fn GetStringTypeExW(_l: u32, k: u32, p: *const u16, n: i32, to: *mut u16) -> Bool { nls::GetStringTypeW(k, p, n, to) }
    fn GetStringTypeExA(_l: u32, k: u32, p: *const u8, n: i32, to: *mut u16) -> Bool {
        let b = if n < 0 { bytes(p).len() + 1 } else { n as usize };
        let w: Vec<u16> = (0..b).map(|i| *p.add(i) as u16).collect();
        nls::GetStringTypeW(k, w.as_ptr(), b as i32, to)
    }
    fn LCMapStringA(_l: u32, f: u32, p: *const u8, n: i32, to: *mut u8, room: i32) -> i32 {
        let len = if n < 0 { bytes(p).len() + 1 } else { n as usize };
        if room == 0 { return len as i32; }
        for i in 0..len.min(room as usize) {
            let c = *p.add(i);
            *to.add(i) = if f & 0x100 != 0 { c.to_ascii_lowercase() } else if f & 0x200 != 0 { c.to_ascii_uppercase() } else { c };
        }
        len.min(room as usize) as i32
    }
    fn GetSystemDefaultUILanguage() -> u16 { 0x409 }
    fn GetSystemWindowsDirectoryW(to: *mut u16, n: u32) -> u32 { put_wide("C:\\Windows", to, n as usize) }
    fn lstrcpynA(to: *mut u8, p: *const u8, n: i32) -> *mut u8 { if n > 0 { let b = bytes(p); put_bytes(&b[..b.len().min(n as usize - 1)], to, n as usize); } to }
    fn IsBadReadPtr(p: u64, _n: usize) -> Bool { (p < 65536) as Bool }
    fn IsTextUnicode(p: *const u16, n: i32, f: *mut i32) -> Bool {
        let mark = n >= 2 && *p == 0xfeff;
        let ascii = n >= 2 && n % 2 == 0 && (0..n as usize / 2).filter(|&i| (1..256).contains(&p.add(i).read_unaligned())).count() * 4 > n as usize;
        if !f.is_null() { *f = 0; }
        (mark || ascii) as Bool
    }

    fn CopyFileExW(a: *const u16, b: *const u16, _f: u64, _d: u64, _c: u64, flags: u32) -> Bool { kernel::CopyFileW(a, b, (flags & 1) as Bool) }
    fn MoveFileWithProgressW(a: *const u16, b: *const u16, _f: u64, _d: u64, flags: u32) -> Bool { kernel::MoveFileExW(a, b, flags) }
    fn ReplaceFileW(old: *const u16, new: *const u16, keep: *const u16, _f: u32, _a: u64, _b: u64) -> Bool {
        if !keep.is_null() { kernel::CopyFileW(old, keep, 0); }
        kernel::MoveFileExW(new, old, 1)
    }
    fn GetDiskFreeSpaceW(n: *const u16, per: *mut u32, size: *mut u32, free: *mut u32, all: *mut u32) -> Bool {
        let (mut a, mut b, mut c) = (0, 0, 0);
        if kernel::GetDiskFreeSpaceExW(n, &mut a, &mut b, &mut c) == 0 { return 0; }
        let cut = |v: u64| (v / 4096).min(u32::MAX as u64) as u32;
        (*per, *size, *free, *all) = (8, 512, cut(a), cut(b));
        1
    }
    fn FileTimeToDosDateTime(t: *const u64, d: *mut u16, m: *mut u16) -> Bool {
        let mut s = [0u16; 8];
        kernel::FileTimeToSystemTime(t, &mut s);
        *d = s[0].saturating_sub(1980) << 9 | s[1] << 5 | s[3];
        *m = s[4] << 11 | s[5] << 5 | (s[6] / 2);
        1
    }
    fn DosDateTimeToFileTime(d: u16, m: u16, to: *mut u64) -> Bool { kernel::SystemTimeToFileTime(&[1980 + (d >> 9), d >> 5 & 15, 0, d & 31, m >> 11, m >> 5 & 63, (m & 31) * 2, 0], to) }
    fn TzSpecificLocalTimeToSystemTime(_z: u64, a: *const [u16; 8], to: *mut [u16; 8]) -> Bool { *to = *a; 1 }
    // An event nobody sets: programs look again when asked to.
    fn FindFirstChangeNotificationW(_p: u64, _t: Bool, _f: u32) -> u64 { sync::CreateEventW(0, 1, 0, 0) }
    fn FindNextChangeNotification(_h: u64) -> Bool { 1 }
    fn FindCloseChangeNotification(h: u64) -> Bool { sync::close(h) as Bool }
    fn GetCompressedFileSizeW(n: *const u16, high: *mut u32) -> u32 {
        let Ok(m) = to_path(&text(n)).metadata() else { set_error(2); return u32::MAX };
        if !high.is_null() { *high = (m.len() >> 32) as u32; }
        m.len() as u32
    }
    fn OpenEventW(_a: u32, _i: Bool, _n: u64) -> u64 { set_error(2); 0 }

    fn GetPrivateProfileStringW(part: *const u16, name: *const u16, other: *const u16, to: *mut u16, room: u32, file: *const u16) -> u32 {
        let t = ini_text(file);
        if part.is_null() { return GetPrivateProfileSectionNamesW(to, room, file); }
        let part = text(part);
        if name.is_null() { return put_list(ini(&t, &part).map(|k| k.0.to_string()).collect(), to, room); }
        let name = text(name);
        let v = ini(&t, &part).find(|k| k.0.eq_ignore_ascii_case(&name)).map_or_else(|| text(other).trim_end().to_string(), |k| k.1.to_string());
        cut_wide(&v, to, room as usize) as u32
    }
    fn GetPrivateProfileIntW(part: *const u16, name: *const u16, other: i32, file: *const u16) -> i32 {
        let (t, part, name) = (ini_text(file), text(part), text(name));
        ini(&t, &part).find(|k| k.0.eq_ignore_ascii_case(&name)).map_or(other, |k| printf::integer(k.1.as_bytes(), 0).0 as i32)
    }
    fn GetPrivateProfileSectionW(part: *const u16, to: *mut u16, room: u32, file: *const u16) -> u32 { put_list(ini(&ini_text(file), &text(part)).map(|k| format!("{}={}", k.0, k.1)).collect(), to, room) }
    fn GetPrivateProfileSectionNamesW(to: *mut u16, room: u32, file: *const u16) -> u32 {
        let t = ini_text(file);
        put_list(t.lines().filter_map(|l| Some(l.trim().strip_prefix('[')?.strip_suffix(']')?.to_string())).collect(), to, room)
    }
    fn WritePrivateProfileStringW(part: *const u16, name: *const u16, v: *const u16, file: *const u16) -> Bool {
        let (t, part) = (ini_text(file), text(part));
        let head = format!("[{part}]");
        let line = (!v.is_null()).then(|| format!("{}={}", text(name), text(v)));
        let (mut out, mut on, mut put, mut seen) = (Vec::new(), false, false, false);
        for l in t.lines() {
            let s = l.trim();
            if s.starts_with('[') {
                if on && !put { out.extend(line.clone()); put = true; }
                on = s.eq_ignore_ascii_case(&head);
                seen |= on;
                if on && name.is_null() { put = true; continue; }
            } else if on {
                if name.is_null() { continue; }
                if s.split_once('=').is_some_and(|k| k.0.trim().eq_ignore_ascii_case(&text(name))) {
                    if !put { out.extend(line.clone()); put = true; }
                    continue;
                }
            }
            out.push(l.to_string());
        }
        if !put && !name.is_null() {
            if !seen { out.push(head); }
            out.extend(line);
        }
        std::fs::write(to_path(&text(file)), out.join("\r\n") + "\r\n").is_ok() as Bool
    }

    fn CreateToolhelp32Snapshot(_f: u32, _p: u32) -> u64 {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let k = format!("programs{}", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let mut list = programs();
        list.reverse();
        if let Ok(mut l) = PROGRAMS.lock() { l.insert(k.clone(), list); }
        handle(Object::Key(Arc::new(k)))
    }
    fn Process32FirstW(h: u64, p: *mut u8) -> Bool { next_program(h, p, true) }
    fn Process32NextW(h: u64, p: *mut u8) -> Bool { next_program(h, p, true) }
    fn Process32First(h: u64, p: *mut u8) -> Bool { next_program(h, p, false) }
    fn Process32Next(h: u64, p: *mut u8) -> Bool { next_program(h, p, false) }

    fn InitOnceBeginInitialize(p: *mut u64, f: u32, again: *mut Bool, v: *mut u64) -> Bool {
        let done = *p & 3 == 2;
        if !done && f & 1 != 0 { return 0; }
        *again = !done as Bool;
        if done && !v.is_null() { *v = *p & !3; }
        1
    }
    fn InitOnceComplete(p: *mut u64, f: u32, v: u64) -> Bool { *p = if f & 4 != 0 { 0 } else { v & !3 | 2 }; 1 }
    fn FreeLibraryAndExitThread(_m: u64, code: u32) { sync::ExitThread(code) }
    // A pool's work: a new thread for each piece.
    fn CreateThreadpoolWork(f: u64, arg: u64, _e: u64) -> u64 { Box::into_raw(Box::new([f, arg])) as u64 }
    fn SubmitThreadpoolWork(w: u64) { let t = sync::CreateThread(0, 0, pool as *const () as u64, w, 0, std::ptr::null_mut()); sync::close(t); }
    fn CloseThreadpoolWork(_w: u64) {}
    fn FreeLibraryWhenCallbackReturns(_i: u64, _m: u64) {}
    fn LocalHandle(p: u64) -> u64 { p }
    fn CreateTimerQueueTimer(to: *mut u64, _q: u64, f: u64, arg: u64, due: u32, every: u32, _g: u32) -> Bool {
        let t: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(true)));
        *to = t as *const AtomicBool as u64;
        let w = Box::into_raw(Box::new([f, arg, due as u64, every as u64, *to])) as u64;
        sync::close(sync::CreateThread(0, 0, timer as *const () as u64, w, 0, std::ptr::null_mut()));
        1
    }
    fn DeleteTimerQueueTimer(_q: u64, t: u64, _e: u64) -> Bool { if t != 0 { (*(t as *const AtomicBool)).store(false, Relaxed); } 1 }
    fn GetProcAddressForCaller(m: u64, n: *const u8, _c: u64) -> u64 { kernel::GetProcAddress(m, n) }

    fn RegQueryInfoKeyW(h: u64, _c: u64, _d: u64, _r: u64, keys: *mut u32, long: *mut u32, _x: u64, values: *mut u32, name: *mut u32, size: *mut u32, _s: u64, _t: u64) -> i32 {
        let mut b = [0u16; 1024];
        let (mut n, mut m) = (0, 0);
        while { let mut l = 1024; advapi::RegEnumKeyExW(h, n, b.as_mut_ptr(), &mut l, 0, 0, 0, 0) == 0 } { n += 1; }
        while { let mut l = 1024; advapi::RegEnumValueW(h, m, b.as_mut_ptr(), &mut l, 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) == 0 } { m += 1; }
        for (p, v) in [(keys, n), (long, 256), (values, m), (name, 1024), (size, 65536)] { if !p.is_null() { *p = v; } }
        0
    }
    fn RegDeleteKeyExW(h: u64, sub: *const u16, _a: u32, _r: u32) -> i32 { advapi::RegDeleteKeyW(h, sub) }
    fn RegDeleteKeyA(h: u64, sub: *const u8) -> i32 { advapi::RegDeleteKeyW(h, utf16(&narrow(sub)).as_ptr()) }
    fn GetTokenInformation(_t: u64, _k: u32, _p: u64, _n: u32, need: *mut u32) -> Bool { *need = 0; set_error(1312); 0 }

    fn ChildWindowFromPointEx(h: u64, p: i64, _f: u32) -> u64 { user::ChildWindowFromPoint(h, p) }
    fn IsCharLowerW(c: u16) -> Bool { char::from_u32(c as u32).is_some_and(|c| c.is_lowercase()) as Bool }
    fn IsCharUpperW(c: u16) -> Bool { char::from_u32(c as u32).is_some_and(|c| c.is_uppercase()) as Bool }
    fn CharLowerBuffA(p: *mut u8, n: u32) -> u32 { std::slice::from_raw_parts_mut(p, n as usize).make_ascii_lowercase(); n }
    fn CharUpperBuffA(p: *mut u8, n: u32) -> u32 { std::slice::from_raw_parts_mut(p, n as usize).make_ascii_uppercase(); n }
    fn CharPrevExA(_c: u16, a: u64, p: u64, _f: u32) -> u64 { if p > a { p - 1 } else { a } }
    fn VkKeyScanExW(c: u16, _l: u64) -> i16 { user::VkKeyScanW(c) }
    fn MapVirtualKeyExW(v: u32, how: u32, _l: u64) -> u32 { user::MapVirtualKeyW(v, how) }
    fn ToUnicodeEx(v: u32, s: u32, k: *const u8, to: *mut u16, n: i32, f: u32, _l: u64) -> i32 { user::ToUnicode(v, s, k, to, n, f) }
    fn ToAscii(v: u32, s: u32, k: *const u8, to: *mut u16, f: u32) -> i32 { user::ToUnicode(v, s, k, to, 1, f) }
    fn GetKeyboardLayoutNameW(to: *mut u16) -> Bool { put_wide("00000409", to, 9); 1 }
    fn GetLastInputInfo(p: *mut [u32; 2]) -> Bool { (*p)[1] = kernel::GetTickCount(); 1 }
    fn FindWindowExA(p: u64, a: u64, _c: u64, _t: u64) -> u64 { let _ = (p, a); 0 }
    fn SendMessageTimeoutA(h: u64, id: u32, w: u64, l: i64, _f: u32, _t: u32, to: *mut i64) -> i64 { let r = user::send_as(h, id, w, l, false); if !to.is_null() { *to = r; } 1 }
    fn OffsetWindowOrgEx(h: u64, x: i32, y: i32, p: *mut (i32, i32)) -> Bool {
        let mut o = (0, 0);
        gdi::SetWindowOrgEx(h, 0, 0, &mut o);
        gdi::SetWindowOrgEx(h, o.0 + x, o.1 + y, std::ptr::null_mut());
        if !p.is_null() { *p = o; }
        1
    }
    fn GetBitmapDimensionEx(_h: u64, p: *mut (i32, i32)) -> Bool { *p = (0, 0); 1 }
    fn GetDCOrgEx(_h: u64, p: *mut (i32, i32)) -> Bool { *p = (0, 0); 1 }
    fn EnumFontFamiliesW(h: u64, _n: u64, f: u64, l: i64) -> i32 { gdi::EnumFontFamiliesExW(h, 0, f, l, 0) }
    fn GetTextExtentExPointA(h: u64, s: *const u8, n: i32, most: i32, fit: *mut i32, dx: *mut i32, to: *mut (i32, i32)) -> Bool {
        let w = utf16(&String::from_utf8_lossy(std::slice::from_raw_parts(s, n.max(0) as usize)));
        gdi::GetTextExtentExPointW(h, w.as_ptr(), w.len() as i32 - 1, most, fit, dx, to)
    }
    fn LoadIconWithScaleDown(m: u64, n: u64, w: i32, h: i32, to: *mut u64) -> i32 { *to = res::LoadImageW(m, n, 1, w, h, 0); if *to == 0 { 0x8000_4005u32 as i32 } else { 0 } }
    fn ImageNtHeader(base: u64) -> u64 { if *(base as *const u16) == 0x5a4d { base + *((base + 60) as *const u32) as u64 } else { 0 } }
}

unsafe extern "win64" fn timer(w: *mut [u64; 5]) -> u32 {
    let [f, arg, due, every, on] = *Box::from_raw(w);
    let f: unsafe extern "win64" fn(u64, u8) = std::mem::transmute(f);
    let on = &*(on as *const AtomicBool);
    let mut next = due;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(next));
        if !on.load(Relaxed) {
            return 0;
        }
        f(arg, 1);
        if every == 0 {
            return 0;
        }
        next = every;
    }
}

unsafe extern "win64" fn pool(w: *const [u64; 2]) -> u32 {
    let f: unsafe extern "win64" fn(u64, u64, u64) = std::mem::transmute((*w)[0]);
    f(0, (*w)[1], w as u64);
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(join("C:\\a\\b", "..\\c.txt"), "C:\\a\\c.txt");
        assert_eq!(join("C:\\a", "\\d"), "C:\\d");
        assert_eq!(join("C:\\a", "D:\\e"), "D:\\e");
        assert_eq!(plain("C:\\..\\x\\.\\y\\"), "C:\\x\\y\\");
        assert_eq!(root("\\\\srv\\share\\f"), 11);
        assert_eq!(extension("C:\\a.b\\c"), 8);
    }

    #[test]
    fn dates() {
        let t = [2026, 12, 3, 23, 0, 5, 9, 0];
        assert_eq!(stamp(t, "ddd d MMM yy, h:mm tt"), "Wed 23 Dec 26, 12:05 AM");
        assert_eq!(stamp(t, "'it''s' HH:mm:ss"), "it's 00:05:09");
    }

    #[test]
    fn colours_go_there_and_back() {
        for c in [0xff, 0xff00, 0xff_0000, 0x80_80_80, 0x20_60_a0] {
            let [h, l, s] = to_hls(c);
            let d = from_hls(h, l, s);
            for i in [0, 8, 16] {
                assert!(
                    ((c >> i & 255) as i32 - (d >> i & 255) as i32).abs() <= 3,
                    "{c:x} {d:x}"
                );
            }
        }
    }

    #[test]
    fn names_in_order() {
        assert!(natural("file9", "File10").is_lt());
        assert!(natural("a", "a").is_eq());
        assert!(natural("a", "ab").is_lt());
    }
}
