//! What is written right before a pipe or a socket is closed arrives,
//! also when the reader looks at that very moment.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;

const ROUNDS: usize = 4000;

fn lost<R: Read, W: Write + Send + 'static>(pair: impl Fn() -> (R, W)) -> usize {
    let (send, take) = mpsc::channel::<W>();
    let writer = std::thread::spawn(move || {
        for mut w in take {
            w.write_all(b"last").unwrap();
        }
    });
    let mut lost = 0;
    for _ in 0..ROUNDS {
        let (mut r, w) = pair();
        send.send(w).unwrap();
        let mut b = Vec::new();
        r.read_to_end(&mut b).unwrap();
        lost += (b != b"last") as usize;
    }
    drop(send);
    writer.join().unwrap();
    lost
}

fn main() {
    println!("pipes: {} lost", lost(|| std::io::pipe().unwrap()));
    println!("sockets: {} lost", lost(|| UnixStream::pair().unwrap()));
}
