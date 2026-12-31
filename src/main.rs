//! The program OpenRecord starts: it speaks on its input and output.

use std::io;
use std::process::ExitCode;
use std::sync::Arc;

use openrecord_plugin_kit::sdk::{PluginSession, SdkError};
use or_network::app::{App, PLUGIN_ID, PLUGIN_VERSION};
use or_network::decode::System;

fn main() -> ExitCode {
    or_network::system::prepare();
    let run = || -> Result<(), SdkError> {
        // The output waits for a whole message: a picture is one write.
        let (input, output) = (io::stdin().lock(), io::stdout().lock());
        let session = PluginSession::connect(input, output, PLUGIN_ID, PLUGIN_VERSION)?;
        App::new(session, Arc::new(System), ".".into()).run()
    };
    match run() {
        Ok(()) | Err(SdkError::Shutdown) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
