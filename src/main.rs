fn main() {
    // Report failures here, using anyhow's `{:#}` format to print the whole context chain on
    // one line, and exit with a non-zero status.
    if let Err(error) = retrosdr::app::run() {
        eprintln!("RetroSDR error: {error:#}");
        std::process::exit(1);
    }
}
