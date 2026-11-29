#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use yanxi_trans_r::gui::{CliAction, help_text, parse_cli_args, run_gui_with_options};

fn attach_parent_console_if_windows() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    match parse_cli_args(std::env::args().skip(1)) {
        Ok(CliAction::Version) => {
            attach_parent_console_if_windows();
            println!("yanxi {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Ok(CliAction::Help) => {
            attach_parent_console_if_windows();
            print!("{}", help_text());
            Ok(())
        }
        Ok(CliAction::Run(options)) => run_gui_with_options(options),
        Err(message) => {
            attach_parent_console_if_windows();
            eprintln!("{message}");
            std::process::exit(2);
        }
    }
}
