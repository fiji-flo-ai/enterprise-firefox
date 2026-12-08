/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

use std::process::ExitCode;

use mock_console::{MockConsole, Options, CONTROL_PREFIX};

const USAGE: &str = "\
Usage: mock-console [--host <ip>] [--port <port>] [--path-prefix <prefix>]

Runs a mock Firefox Enterprise console until interrupted.

  --host <ip>              Address to listen on (default 127.0.0.1)
  --port <port>            Port to listen on (default 0: a free port)
  --path-prefix <prefix>   Serve the console under this path, such as /foo";

fn parse_options() -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--host" => {
                options.host = value()?
                    .parse()
                    .map_err(|e| format!("invalid --host: {e}"))?
            }
            "--port" => {
                options.port = value()?
                    .parse()
                    .map_err(|e| format!("invalid --port: {e}"))?
            }
            "--path-prefix" => options.path_prefix = value()?,
            "-h" | "--help" => return Err(String::new()),
            _ => return Err(format!("unknown argument: {arg}")),
        }
    }
    Ok(options)
}

fn main() -> ExitCode {
    let options = match parse_options() {
        Ok(options) => options,
        Err(message) if message.is_empty() => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("{message}\n\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    let console = match MockConsole::start_with(options) {
        Ok(console) => console,
        Err(e) => {
            eprintln!("Could not start the mock console: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!("Mock console listening on {}", console.base_url());
    println!("Control endpoints under {}", console.url(CONTROL_PREFIX));
    loop {
        std::thread::park();
    }
}
