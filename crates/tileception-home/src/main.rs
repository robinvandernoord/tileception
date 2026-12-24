//! `tileception-home`: the smart home plugin for Tileception and the
//! commands that set it up.

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match tileception_home::cli::run(&args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("tileception-home: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
