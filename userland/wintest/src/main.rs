//! A Windows program: built for Windows and run on SegOS by the tests,
//! through segwin. Without arguments it tries files, threads and the like
//! and prints what came out; `window FILE` opens a green window, and
//! writes what is typed there up to a full stop to FILE; `terminal` says
//! whether it prints to one.

#![cfg_attr(windows, allow(unsafe_op_in_unsafe_fn))]

#[cfg(not(windows))]
fn main() {
    eprintln!("wintest: this is a program for Windows");
}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("terminal") => {
            use std::io::IsTerminal;
            print!("{}-", std::io::stdout().is_terminal());
        }
        Some("window") => window::open(&args[2]),
        Some("child") => {
            println!("child {}", args[2]);
            std::process::exit(7);
        }
        _ => {
            if let Err(e) = console(&args[1..]) {
                println!("WINDOWS-ERROR {e}");
                std::process::exit(1);
            }
        }
    }
}

#[cfg(windows)]
fn console(args: &[String]) -> std::io::Result<()> {
    use std::collections::HashMap;
    use std::io::Read;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    // Files, with a name that is not ASCII, in a folder of their own.
    let dir = std::env::temp_dir().join(format!("wintest-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let file = dir.join("été.txt");
    std::fs::write(&file, "one\ntwo\nthree\n")?;
    let lines = std::fs::read_to_string(&file)?.lines().count();
    let named = std::fs::read_dir(&dir)?
        .flatten()
        .any(|e| e.file_name() == "été.txt");
    std::fs::remove_dir_all(&dir)?;

    // Threads that wait for each other.
    let state = Arc::new((Mutex::new(HashMap::new()), Condvar::new()));
    let threads: Vec<_> = (0..4u64)
        .map(|i| {
            let s = state.clone();
            std::thread::spawn(move || {
                let sum: u64 = (0..=1000 * i).sum();
                s.0.lock().unwrap().insert(i, sum);
                s.1.notify_all();
            })
        })
        .collect();
    let all = state.0.lock().unwrap();
    let all = state.1.wait_while(all, |m| m.len() < 4).unwrap();
    let total: u64 = all.values().sum();
    drop(all);
    for t in threads {
        t.join().unwrap();
    }

    let start = Instant::now();
    std::thread::sleep(Duration::from_millis(50));
    let slept = start.elapsed() >= Duration::from_millis(50);

    // Another Windows program, and what it prints.
    let mut child = std::process::Command::new(std::env::current_exe()?)
        .args(["child", "a b"])
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    let mut said = String::new();
    child.stdout.take().unwrap().read_to_string(&mut said)?;
    let code = child.wait()?.code().unwrap_or(-1);

    println!(
        "WINDOWS-{lines}-{named}-{total}-{slept}-[{}]-{code}-{}",
        said.trim(),
        args.join("+")
    );
    Ok(())
}

#[cfg(windows)]
mod window {
    use std::cell::RefCell;

    #[repr(C)]
    struct Class {
        style: u32,
        proc: unsafe extern "system" fn(usize, u32, usize, isize) -> isize,
        extra: [i32; 2],
        instance: usize,
        icon: usize,
        cursor: usize,
        brush: usize,
        menu: *const u16,
        name: *const u16,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassW(c: *const Class) -> u16;
        fn CreateWindowExW(
            ex: u32,
            class: *const u16,
            title: *const u16,
            style: u32,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            parent: usize,
            menu: usize,
            instance: usize,
            param: usize,
        ) -> usize;
        fn DefWindowProcW(h: usize, id: u32, w: usize, l: isize) -> isize;
        fn GetMessageW(m: *mut [usize; 6], h: usize, from: u32, to: u32) -> i32;
        fn TranslateMessage(m: *const [usize; 6]) -> i32;
        fn DispatchMessageW(m: *const [usize; 6]) -> isize;
        fn PostQuitMessage(code: i32);
        fn DestroyWindow(h: usize) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateSolidBrush(colour: u32) -> usize;
    }

    thread_local! {
        static TYPED: RefCell<String> = const { RefCell::new(String::new()) };
    }

    unsafe extern "system" fn on(h: usize, id: u32, w: usize, l: isize) -> isize {
        match id {
            0x102 => {
                let c = char::from_u32(w as u32).unwrap_or('?');
                if c == '.' {
                    DestroyWindow(h);
                } else {
                    TYPED.with_borrow_mut(|t| t.push(c));
                }
                0
            }
            2 => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(h, id, w, l),
        }
    }

    pub fn open(file: &str) {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let name = wide("wintest");
        unsafe {
            let class = Class {
                style: 0,
                proc: on,
                extra: [0; 2],
                instance: 0,
                icon: 0,
                cursor: 0,
                brush: CreateSolidBrush(0x00_c0_00),
                menu: std::ptr::null(),
                name: name.as_ptr(),
            };
            RegisterClassW(&class);
            // An ordinary window, shown maximized.
            let style = 0x11cf_0000;
            let title = wide("A Windows program");
            let at = i32::MIN;
            let h = CreateWindowExW(
                0,
                name.as_ptr(),
                title.as_ptr(),
                style,
                at,
                at,
                at,
                at,
                0,
                0,
                0,
                0,
            );
            assert!(h != 0, "no window");
            let mut m = [0; 6];
            while GetMessageW(&mut m, 0, 0, 0) > 0 {
                TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        std::fs::write(file, TYPED.take()).expect("writing what was typed");
    }
}
