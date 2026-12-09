//! A stand-in GitHub for trying the relay by hand:
//! `cargo run --example fake_github -- 127.0.0.1:8081 owner/name`, then run
//! the relay with `GITHUB_API_URL=http://127.0.0.1:8081`. Every issue it
//! receives is printed as one line of JSON.
#![allow(clippy::unwrap_used, reason = "a development tool fails loudly")]

#[path = "../tests/support/mod.rs"]
mod support;

fn main() {
    let mut arguments = std::env::args().skip(1);
    let listen = arguments.next().unwrap_or_else(|| "127.0.0.1:8081".into());
    let repository = arguments.next().unwrap_or_else(|| "owner/name".into());
    let fake = support::FakeGitHub::start(&listen, &repository, None);
    eprintln!("stand-in GitHub for {repository} at {}", fake.url);
    let mut printed = 0;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(200));
        let issues = fake.issues.lock().unwrap();
        for issue in issues.iter().skip(printed) {
            println!("{issue}");
        }
        printed = issues.len();
    }
}
