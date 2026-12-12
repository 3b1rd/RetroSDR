//! Command-line options and the start-up choice of a device.
//!
//! This all happens before the terminal switches to the full-screen interface, so plain line
//! input and output work. The selection logic takes its input and output as parameters so that
//! it can be tested without a real terminal.

use crate::hardware::DeviceInfo;
use anyhow::{Result, anyhow, bail};
use std::io::{BufRead, Write};

/// The text printed by `--help`.
pub const USAGE: &str = "\
RetroSDR: a terminal SDR receiver

Usage: retrosdr [options]

Options:
  -l, --list         List the attached SDR devices and exit
  -d, --device N     Use device number N from the list, without asking
  -h, --help         Show this help

With several devices attached and no --device option, the program asks which one to use.";

/// Options given on the command line.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Args {
    /// `--list`: print the devices and exit.
    pub list: bool,
    /// `--help`: print the usage and exit.
    pub help: bool,
    /// `--device N`: the device to use, counted from 1 as in the menu.
    pub device: Option<usize>,
}

fn parse_device_number(text: &str) -> Result<usize> {
    match text.trim().parse::<usize>() {
        Ok(number) if number >= 1 => Ok(number),
        _ => bail!("The device number must be 1 or higher, got \"{text}\""),
    }
}

/// Parses the command-line arguments, without the program name.
pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<Args> {
    let mut parsed = Args::default();
    let mut args = args.into_iter();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => parsed.help = true,
            "-l" | "--list" => parsed.list = true,
            "-d" | "--device" => {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("{arg} needs a device number"))?;
                parsed.device = Some(parse_device_number(&value)?);
            }
            other => match other.strip_prefix("--device=") {
                Some(value) => parsed.device = Some(parse_device_number(value)?),
                None => bail!("Unknown option: {other}\n\n{USAGE}"),
            },
        }
    }

    Ok(parsed)
}

/// Prints the numbered list of devices.
pub fn print_devices(output: &mut impl Write, devices: &[DeviceInfo]) -> Result<()> {
    for (position, device) in devices.iter().enumerate() {
        writeln!(output, "  {}) {}", position + 1, device.label())?;
    }

    Ok(())
}

/// Decides which of `devices` to use and returns its position in the slice.
///
/// - With `requested` (the `--device` option, counted from 1) that device is used.
/// - With a single device it is used without asking.
/// - With several devices and an `interactive` terminal the user is asked for a number. An empty
///   answer picks the device that matches `remembered` (the key saved by the last run) or the
///   first one. `q`, or the end of the input, gives `Ok(None)`: the user chose to quit.
/// - With several devices and no terminal (a script, a service) nobody can be asked, so the
///   remembered or the first device is used.
pub fn choose_device(
    devices: &[DeviceInfo],
    requested: Option<usize>,
    remembered: &str,
    interactive: bool,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> Result<Option<usize>> {
    if devices.is_empty() {
        bail!(
            "No supported SDR device found. Check that it is plugged in and that you may \
             access it (see Troubleshooting in the README)"
        );
    }

    if let Some(number) = requested {
        if number > devices.len() {
            bail!(
                "Device {number} does not exist, {} found. Use --list to see them",
                devices.len()
            );
        }

        return Ok(Some(number - 1));
    }

    if devices.len() == 1 {
        return Ok(Some(0));
    }

    let default = devices
        .iter()
        .position(|device| device.key().as_deref() == Some(remembered))
        .unwrap_or(0);

    if !interactive {
        writeln!(
            output,
            "Several devices found, using {}: {}",
            default + 1,
            devices[default].label()
        )?;
        return Ok(Some(default));
    }

    writeln!(output, "Several SDR devices found:")?;
    print_devices(output, devices)?;

    loop {
        write!(
            output,
            "Select a device [{}] (q to quit): ",
            default + 1
        )?;
        output.flush()?;

        let mut line = String::new();

        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }

        let answer = line.trim();

        if answer.is_empty() {
            return Ok(Some(default));
        }

        if answer.eq_ignore_ascii_case("q") {
            return Ok(None);
        }

        match answer.parse::<usize>() {
            Ok(number) if (1..=devices.len()).contains(&number) => return Ok(Some(number - 1)),
            _ => writeln!(output, "Enter a number from 1 to {}.", devices.len())?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::DeviceKind;
    use std::io::Cursor;

    fn device(index: u32, serial: Option<&str>) -> DeviceInfo {
        DeviceInfo {
            kind: DeviceKind::RtlSdr,
            index,
            name: "Generic RTL2832U".into(),
            serial: serial.map(str::to_string),
        }
    }

    fn two_devices() -> Vec<DeviceInfo> {
        vec![device(0, Some("AAA")), device(1, Some("BBB"))]
    }

    fn choose(
        devices: &[DeviceInfo],
        requested: Option<usize>,
        remembered: &str,
        interactive: bool,
        typed: &str,
    ) -> (Result<Option<usize>>, String) {
        let mut input = Cursor::new(typed.as_bytes().to_vec());
        let mut output = Vec::new();
        let result = choose_device(
            devices,
            requested,
            remembered,
            interactive,
            &mut input,
            &mut output,
        );

        (result, String::from_utf8(output).unwrap())
    }

    fn args(list: &[&str]) -> Result<Args> {
        parse_args(list.iter().map(|text| text.to_string()))
    }

    #[test]
    fn no_devices_is_an_error() {
        let (result, _) = choose(&[], None, "", true, "");
        assert!(result.is_err());
    }

    #[test]
    fn a_single_device_is_used_without_asking() {
        let (result, output) = choose(&[device(0, None)], None, "", true, "");
        assert_eq!(result.unwrap(), Some(0));
        assert!(output.is_empty());
    }

    #[test]
    fn a_typed_number_selects_that_device() {
        let (result, _) = choose(&two_devices(), None, "", true, "2\n");
        assert_eq!(result.unwrap(), Some(1));
    }

    #[test]
    fn an_empty_answer_picks_the_first_device() {
        let (result, _) = choose(&two_devices(), None, "", true, "\n");
        assert_eq!(result.unwrap(), Some(0));
    }

    #[test]
    fn an_empty_answer_picks_the_remembered_device() {
        let (result, output) = choose(&two_devices(), None, "rtlsdr:BBB", true, "\n");
        assert_eq!(result.unwrap(), Some(1));
        assert!(output.contains("[2]"));
    }

    #[test]
    fn a_bad_answer_asks_again() {
        let (result, output) = choose(&two_devices(), None, "", true, "9\nabc\n1\n");
        assert_eq!(result.unwrap(), Some(0));
        assert_eq!(output.matches("Enter a number from 1 to 2.").count(), 2);
    }

    #[test]
    fn q_and_end_of_input_quit() {
        let (result, _) = choose(&two_devices(), None, "", true, "q\n");
        assert_eq!(result.unwrap(), None);

        let (result, _) = choose(&two_devices(), None, "", true, "");
        assert_eq!(result.unwrap(), None);
    }

    #[test]
    fn without_a_terminal_nobody_is_asked() {
        let (result, output) = choose(&two_devices(), None, "rtlsdr:BBB", false, "");
        assert_eq!(result.unwrap(), Some(1));
        assert!(output.contains("using 2"));
    }

    #[test]
    fn the_device_option_skips_the_menu() {
        let (result, output) = choose(&two_devices(), Some(2), "", true, "");
        assert_eq!(result.unwrap(), Some(1));
        assert!(output.is_empty());

        let (result, _) = choose(&two_devices(), Some(3), "", true, "");
        assert!(result.is_err());
    }

    #[test]
    fn options_are_parsed() {
        assert_eq!(args(&[]).unwrap(), Args::default());
        assert!(args(&["--list"]).unwrap().list);
        assert!(args(&["-h"]).unwrap().help);
        assert_eq!(args(&["-d", "2"]).unwrap().device, Some(2));
        assert_eq!(args(&["--device", "3"]).unwrap().device, Some(3));
        assert_eq!(args(&["--device=4"]).unwrap().device, Some(4));
    }

    #[test]
    fn bad_options_are_rejected() {
        assert!(args(&["--device"]).is_err());
        assert!(args(&["--device", "0"]).is_err());
        assert!(args(&["--device", "x"]).is_err());
        assert!(args(&["--bogus"]).is_err());
    }

    #[test]
    fn a_device_without_a_serial_has_no_key() {
        assert_eq!(device(0, None).key(), None);
        assert_eq!(device(0, Some("AAA")).key().as_deref(), Some("rtlsdr:AAA"));
    }
}
