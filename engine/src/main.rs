use std::process;

use ctx_engine::{ErrorResponse, read_request_from_stdin, run};

fn main() {
    let request = match read_request_from_stdin() {
        Ok(request) => request,
        Err(error) => {
            emit_error(&error);
            process::exit(1);
        }
    };

    match run(request) {
        Ok(response) => {
            println!(
                "{}",
                serde_json::to_string(&response).expect("response JSON serialization should work")
            );
        }
        Err(error) => {
            emit_error(&error);
            process::exit(1);
        }
    }
}

fn emit_error(error: &str) {
    println!(
        "{}",
        serde_json::to_string(&ErrorResponse { error })
            .expect("error JSON serialization should work")
    );
}
