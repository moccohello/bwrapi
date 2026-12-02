//! A child process that holds a lane of a block the test's own process created, for the tests of a holder that dies.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};

const PARENT: &str = "BWRAPI_TEST_HOLDER_PARENT";

/// Runs the ignored test `name` in a child process and waits until it holds its lane.
pub(crate) fn spawn(name: &str) -> (Child, usize) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--ignored", "--nocapture", "--test-threads=1"])
        .env(PARENT, std::process::id().to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let lines = BufReader::new(child.stdout.take().unwrap()).lines();
    for line in lines.map_while(Result::ok) {
        // The harness prints the test's name on the same line.
        if let Some((_, lane)) = line.split_once("held ") {
            return (child, lane.trim().parse().unwrap());
        }
    }
    child.wait().unwrap();
    panic!("the child ended without holding a lane");
}

pub(crate) fn parent() -> Option<u32> {
    std::env::var(PARENT).ok()?.parse().ok()
}

pub(crate) fn map<T>(name: &[u16]) -> &'static T {
    use windows_sys::Win32::System::Memory::FILE_MAP_ALL_ACCESS;
    let view = crate::mapping::open_view(name, FILE_MAP_ALL_ACCESS, std::mem::size_of::<T>()).expect("the parent's mapping");
    let block = unsafe { &*view.view.Value.cast::<T>() };
    std::mem::forget(view);
    block
}

pub(crate) fn hold(lane: usize) -> ! {
    println!("held {lane}");
    std::io::stdout().flush().unwrap();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}
