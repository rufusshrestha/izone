// izone/src/commands/zones.rs

use reqwest::blocking::Client;
use serde_json::{json, Value};
use colored::Colorize;
use std::thread; // Added for sleep functionality
use std::time::Duration; // Added for duration specification

// Corrected imports for API functions and added get_visible_length from helpers
use crate::api::{make_query_request, make_command_request};
use crate::constants;
use crate::helpers::{format_temp, get_battery_level_text, get_zone_type_text, get_visible_length, get_sensor_fault_text, get_rf_signal_text}; // Added get_colored_system_mode
use crate::models::ZonesV2Response; // Removed ZoneListV2Response from here, will use full path where needed

// New helper function to get colored zone mode text
pub fn get_colored_zone_mode(mode: u8) -> String {
    match mode {
        1 => "OPEN".yellow().to_string(),
        2 => "OFF".red().to_string(),
        3 => "CLIMATE".green().to_string(),
        4 => "OVERRIDE".yellow().to_string(),
        5 => "CONSTANT".yellow().to_string(),
        _ => format!("UNKNOWN ({})", mode).normal().to_string(),
    }
}

/// Refuse to change airflow while it's locked on the controller.
/// AirflowLock locks both min and max; AirflowMinLock locks min only.
fn check_airflow_lock(client: &Client, min: bool) {
    let sys = make_query_request(client, json!({ "iZoneV2Request": { "Type": 1, "No": 0, "No1": 0 } }))
        .ok()
        .and_then(|v| v.get("SystemV2").cloned());
    let Some(sys) = sys else { return }; // can't tell; let the controller decide
    let flag = |k: &str| sys.get(k).and_then(|v| v.as_i64()) == Some(1);
    let (locked, setting, command) = if flag("AirflowLock") {
        (true, "Airflow lock (min and max)", "izone config set-airflow-lock false")
    } else if min && flag("AirflowMinLock") {
        (true, "Minimum airflow lock", "izone config set-airflow-min-lock false")
    } else {
        (false, "", "")
    };
    if locked {
        eprintln!("{}", format!("Error: {} airflow adjustment is locked by \"{}\".", if min { "Minimum" } else { "Maximum" }, setting).red());
        eprintln!("Unlock it first: {}", command);
        std::process::exit(1);
    }
}

// ----------------------------------------------------------------------------
// Zones by name: names are read live from the controller (where they're stored), so renames
// made anywhere (web UI, wall controller, `izone zone … set-name`) work straight away.
// ----------------------------------------------------------------------------

/// How many zones this system has.
pub fn zone_count(client: &Client) -> Result<u8, String> {
    let v = make_query_request(client, json!({ "iZoneV2Request": { "Type": 1, "No": 0, "No1": 0 } }))?;
    v["SystemV2"]["NoOfZones"].as_u64().map(|n| n.min(14) as u8).ok_or_else(|| "Unexpected controller response (no zone count)".to_string())
}

/// A zone's name as stored on the controller (tidy it with `helpers::pretty_name` to show it).
fn zone_name_at(client: &Client, index: u8) -> Result<String, String> {
    let v = make_query_request(client, json!({ "iZoneV2Request": { "Type": 2, "No": index, "No1": 0 } }))?;
    Ok(v["ZonesV2"]["Name"].as_str().unwrap_or("").trim().to_string())
}

/// A zone's mode (1 open, 2 closed, 3 Climate, 4 override, 5 constant).
fn zone_mode_at(client: &Client, index: u8) -> Result<u64, String> {
    let v = make_query_request(client, json!({ "iZoneV2Request": { "Type": 2, "No": index, "No1": 0 } }))?;
    v["ZonesV2"]["Mode"].as_u64().ok_or_else(|| "Unexpected controller response (no zone mode)".to_string())
}

/// ZoneMode for Climate ("auto"): the controller holds the zone at its setpoint.
const ZONE_MODE_CLIMATE: u64 = 3;

/// "Master Bed", "master_bed", "MASTER-BED" -> "masterbed"
fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// The words of a name, squashed: "Kid's Den" -> ["kids", "den"]; "Lounge/Dining" ->
/// ["lounge", "dining"]. Words are split at spaces, `_`, `-` and `/`.
fn words(s: &str) -> Vec<String> {
    s.split(|c: char| c.is_whitespace() || matches!(c, '_' | '-' | '/')).map(squash).filter(|w| !w.is_empty()).collect()
}

/// Pick a zone by number, or by name (names come from the controller), in this order: the exact
/// name (ignoring case, spaces and punctuation), the start of the name, then the start of any word
/// in it ("den" finds "Kid's Den"). Several zones matching at the same step is never guessed.
/// Returns (index, name tidied for display).
pub fn find_zone(client: &Client, input: &str) -> Result<(u8, String), String> {
    match find_zone_raw(client, input) {
        Ok((i, n)) => Ok((i, crate::helpers::pretty_name(&n))),
        Err(Miss::Several(many)) => Err(several_message(input, &many)),
        Err(Miss::Other(e)) => Err(e),
    }
}

/// Why a name didn't pick exactly one zone.
enum Miss {
    /// Several zones matched equally well: (index, stored name).
    Several(Vec<(u8, String)>),
    Other(String),
}

fn several_message(input: &str, many: &[(u8, String)]) -> String {
    format!(
        "'{}' matches more than one zone: {}. Type more of the name, or the zone number.",
        input,
        many.iter().map(|(i, n)| format!("{}={}", i, crate::helpers::pretty_name(n))).collect::<Vec<_>>().join(", ")
    )
}

fn find_zone_raw(client: &Client, input: &str) -> Result<(u8, String), Miss> {
    let count = zone_count(client).map_err(Miss::Other)?;
    let input = input.trim();
    let listing = |all: &[(u8, String)]| all.iter().map(|(i, n)| format!("{}={}", i, crate::helpers::pretty_name(n))).collect::<Vec<_>>().join(", ");
    if !input.is_empty() && input.chars().all(|c| c.is_ascii_digit()) {
        return match input.parse::<u8>() {
            Ok(i) if i < count => Ok((i, zone_name_at(client, i).map_err(Miss::Other)?)),
            _ => Err(Miss::Other(format!("There's no zone {} (this system has zones 0-{}; see `izone zone`).", input, count.saturating_sub(1)))),
        };
    }
    let want = squash(input);
    let mut all = Vec::new();
    for i in 0..count {
        let name = zone_name_at(client, i).map_err(Miss::Other)?;
        if !want.is_empty() && squash(&name) == want {
            return Ok((i, name)); // exact match: no need to read the rest
        }
        all.push((i, name));
    }
    if want.is_empty() {
        return Err(Miss::Other(format!("Unknown zone '{}'. Zones on your controller (number=name): {}", input, listing(&all))));
    }
    // The start of the whole name, else the start of any word in it.
    for matches in [
        all.iter().filter(|(_, n)| squash(n).starts_with(&want)).collect::<Vec<_>>(),
        all.iter().filter(|(_, n)| words(n).iter().any(|w| w.starts_with(&want))).collect::<Vec<_>>(),
    ] {
        match matches.as_slice() {
            [] => continue,
            [one] => return Ok((*one).clone()),
            many => return Err(Miss::Several(many.iter().map(|m| (*m).clone()).collect())),
        }
    }
    Err(Miss::Other(format!("Unknown zone '{}'. Zones on your controller (number=name): {}", input, listing(&all))))
}

/// `find_zone`, for a person at the CLI: if several zones match, they choose from a menu; any
/// other problem is explained and the program exits.
pub fn find_zone_or_exit(client: &Client, input: &str) -> (u8, String) {
    match find_zone_raw(client, input) {
        Ok((i, n)) => (i, crate::helpers::pretty_name(&n)),
        Err(Miss::Several(many)) if crate::progress::interactive() => {
            let items: Vec<(String, String)> = many.iter().map(|(i, n)| (i.to_string(), crate::helpers::pretty_name(n))).collect();
            match crate::progress::pick(&format!("'{}' matches more than one zone:", input), &items, 0) {
                Some(k) => (many[k].0, items[k].1.clone()),
                None => {
                    eprintln!("Cancelled.");
                    std::process::exit(1);
                }
            }
        }
        Err(Miss::Several(many)) => {
            eprintln!("{}", format!("Error: {}", several_message(input, &many)).red());
            crate::helpers::exit_with_usage();
        }
        Err(Miss::Other(e)) => {
            eprintln!("{}", format!("Error: {}", e).red());
            crate::helpers::exit_with_usage();
        }
    }
}

pub fn control_zone(client: &Client, zone_name: &str, action: &str, value: Option<&str>) {
    let (zone_index, zone_label) = find_zone_or_exit(client, zone_name);
    let zone_name = zone_label.as_str();

    let capitalized_zone_name = {
        let mut chars = zone_name.chars();
        match chars.next() {
            None => String::new(),
            Some(f) => f.to_uppercase().collect::<String>() + chars.as_str(),
        }
    };

    const BOX_WIDTH: usize = 70; // Increased box width for zone control messages
    const PADDING_WIDTH: usize = BOX_WIDTH - 2;

    // Initialize command_data directly from the match expression
    let command_data: Option<Value> = match action {
        "status" | "stat" => {
            get_zone_status(client, zone_name);
            return; // Exit function after displaying status, no command to send
        }
        "temp" => {
            get_zone_temperature(client, zone_name);
            return; // Exit function after displaying temperature, no command to send
        }
        "open" => Some(json!({"ZoneMode":{"Index":zone_index,"Mode":1}})), // Open mode
        "off" => Some(json!({"ZoneMode":{"Index":zone_index,"Mode":2}})), // Off mode
        "on" | "auto" => Some(json!({"ZoneMode":{"Index":zone_index,"Mode":3}})), // Auto mode (ON)
        "override" => Some(json!({"ZoneMode":{"Index":zone_index,"Mode":4}})), // Override mode
        "constant" => Some(json!({"ZoneMode":{"Index":zone_index,"Mode":5}})), // Constant mode
        "set_setpoint" => {
            let setpoint_raw = value.expect("Setpoint temperature is required for set_setpoint action.");
            let setpoint_float: f32 = setpoint_raw.parse().unwrap_or_else(|_| {
                eprintln!("{}", format!("Error: Invalid setpoint temperature '{}'. Must be a number (e.g. 22.5).", setpoint_raw).red());
                crate::helpers::exit_with_usage();
            });
            let setpoint_int = (setpoint_float * 100.0).round() as u32;

            if setpoint_int < 1500 || setpoint_int > 3000 || setpoint_int % 50 != 0 {
                eprintln!(
                    "{}Setpoint temperature '{}' must be 15.0-30.0°C in 0.5°C steps.",
                    "Error: ".red(),
                    setpoint_raw
                );
                crate::helpers::exit_with_usage();
            }
            Some(json!({"ZoneSetpoint":{"Index":zone_index,"Setpoint":setpoint_int}}))
        }
        "set_max_air" => {
            let percentage_raw = value.expect("Max air percentage is required.");
            let percentage: u8 = percentage_raw.parse().unwrap_or_else(|_| {
                eprintln!("{}", format!("Error: Invalid percentage '{}'. Must be a whole number 0-100.", percentage_raw).red());
                crate::helpers::exit_with_usage();
            });
            if percentage > 100 {
                eprintln!("{}", "Error: Max air percentage cannot exceed 100.".red());
                crate::helpers::exit_with_usage();
            }
            if percentage % 5 != 0 {
                eprintln!("{}", "Error: Max air percentage must be in steps of 5.".red());
                crate::helpers::exit_with_usage();
            }
            check_airflow_lock(client, false);
            Some(json!({"ZoneMaxAir":{"Index":zone_index,"MaxAir":percentage}}))
        }
        "set_min_air" => {
            let percentage_raw = value.expect("Min air percentage is required.");
            let percentage: u8 = percentage_raw.parse().unwrap_or_else(|_| {
                eprintln!("{}", format!("Error: Invalid percentage '{}'. Must be a whole number 0-100.", percentage_raw).red());
                crate::helpers::exit_with_usage();
            });
            if percentage > 100 { // Although min, still sensible to cap at 100
                eprintln!("{}", "Error: Min air percentage cannot exceed 100.".red());
                crate::helpers::exit_with_usage();
            }
            if percentage % 5 != 0 {
                eprintln!("{}", "Error: Min air percentage must be in steps of 5.".red());
                crate::helpers::exit_with_usage();
            }
            check_airflow_lock(client, true);
            Some(json!({"ZoneMinAir":{"Index":zone_index,"MinAir":percentage}}))
        }
        "set_name" => {
            let new_name = value.expect("New zone name is required.");
            if new_name.trim().is_empty() {
                eprintln!("{}", "Error: Zone name cannot be empty.".red());
                crate::helpers::exit_with_usage();
            }
            if new_name.len() > 15 {
                eprintln!("{}", "Error: Zone name cannot exceed 15 characters.".red());
                crate::helpers::exit_with_usage();
            }
            Some(json!({"ZoneName":{"Index":zone_index,"Name":new_name}}))
        }
        "summary" => { // Handle summary action
            // This action doesn't send a command to a specific zone,
            // but rather calls the summary function directly.
            // No command_data is generated here.
            None
        }
        _ => {
            eprintln!(
                "{}{}{}",
                "Error: Unknown zone action '".red(),
                action.red(),
                "'.\nAvailable actions for zones: status, temp, on, off, open, auto, override, constant, set-setpoint, set-max-air, set-min-air, set-name, summary.".red()
            );
            crate::helpers::exit_with_usage(); // Exit if unknown action, no command_data to return
        }
    };

    // Only make a command request if command_data is Some
    if let Some(cmd_data) = command_data {
        // The controller switches a zone to Climate whenever its setpoint is set. For a zone that
        // isn't in Climate (e.g. closed), the setpoint is only saved for later: its mode is put back.
        let restore_mode = if action == "set_setpoint" {
            zone_mode_at(client, zone_index).ok().filter(|m| *m != ZONE_MODE_CLIMATE)
        } else {
            None
        };

        make_command_request(client, cmd_data.clone()) // Use .clone() to allow sending the same data twice
            .expect(&format!("Failed to execute '{}' for zone '{}'", action, zone_name));

        // If the action is "set_setpoint", call the API a second time after a delay
        if action == "set_setpoint" {
            thread::sleep(Duration::from_millis(100)); // 0.1 second delay
            make_command_request(client, cmd_data)
                .expect(&format!("Failed to re-execute '{}' for zone '{}' after delay", action, zone_name));
        }
        if let Some(mode) = restore_mode {
            thread::sleep(Duration::from_millis(100));
            make_command_request(client, json!({"ZoneMode": {"Index": zone_index, "Mode": mode}}))
                .expect(&format!("Failed to restore the mode of zone '{}'", zone_name));
        }

        println!("╔{}╗", "═".repeat(BOX_WIDTH));
        println!("║ {:^padding_width$} ║", format!("Zone Control: {}", capitalized_zone_name), padding_width = PADDING_WIDTH);
        println!("╠{}╣", "═".repeat(BOX_WIDTH));
        let message = match action {
            "on" | "auto" => format!("Zone '{}' successfully set to {} mode.", capitalized_zone_name.green(), "Auto".green()),
            "off" => format!("Zone '{}' successfully turned {}.", capitalized_zone_name.green(), "OFF".red()),
            "open" => format!("Zone '{}' successfully set to {} mode.", capitalized_zone_name.green(), "OPEN".yellow()),
            "override" => format!("Zone '{}' successfully set to {} mode.", capitalized_zone_name.green(), "Override".yellow()),
            "constant" => format!("Zone '{}' successfully set to {} mode.", capitalized_zone_name.green(), "Constant".yellow()),
            "set_setpoint" => {
                let setpoint_raw = value.expect("Setpoint temperature is required for set_setpoint action.");
                if restore_mode.is_some() {
                    // The zone keeps its mode (e.g. closed); the target applies once it's in Climate.
                    format!("Zone '{}' target {}°C saved for Climate mode.", capitalized_zone_name.green(), setpoint_raw.green())
                } else {
                    format!("Setpoint for zone '{}' successfully set to {}°C", capitalized_zone_name.green(), setpoint_raw.green())
                }
            },
            "set_max_air" => {
                let percentage_raw = value.expect("Max air percentage is required.");
                format!("Max air for zone '{}' successfully set to {}%.", capitalized_zone_name.green(), percentage_raw.green())
            },
            "set_min_air" => {
                let percentage_raw = value.expect("Min air percentage is required.");
                format!("Min air for zone '{}' successfully set to {}%.", capitalized_zone_name.green(), percentage_raw.green())
            },
            "set_name" => {
                let new_name = value.expect("New zone name is required.");
                format!("Zone '{}' successfully renamed to '{}'.", capitalized_zone_name.green(), new_name.green())
            },
            _ => format!("Action '{}' for zone '{}' successful.", action.green(), capitalized_zone_name.green()),
        };
        // Adjusted padding for messages in control_zone to fix off-by-one alignment
        let visible_message_length = get_visible_length(&message);
        let spaces_needed = PADDING_WIDTH.saturating_sub(visible_message_length);
        println!("║ {}{}{} ║", message, " ".repeat(spaces_needed), "");
        println!("╚{}╝", "═".repeat(BOX_WIDTH));
    }
}


pub fn get_zone_status(client: &Client, zone_name: &str) {
    let (zone_index, zone_label) = find_zone_or_exit(client, zone_name);
    let zone_name = zone_label.as_str();

    // Changed Type from 3 to 2 for zone status queries
    let query_data = json!({ "iZoneV2Request": { "Type": 2, "No": zone_index, "No1": 0 } });

    const BOX_WIDTH: usize = 60; // Slightly wider box for detailed zone status
    const PADDING_WIDTH: usize = BOX_WIDTH - 2;
    const LABEL_WIDTH: usize = 20;

    println!("╔{}╗", "═".repeat(BOX_WIDTH));
    println!("║ {:^padding_width$} ║", format!("ZONE STATUS: {}", zone_name.to_uppercase()), padding_width = PADDING_WIDTH);
    println!("╠{}╣", "═".repeat(BOX_WIDTH));

    let response_value = match make_query_request(client, query_data) {
        Ok(val) => val,
        Err(e) => {
            eprintln!("{}", format!("Error querying zone status: {}", e).red());
            crate::helpers::exit_with_usage();
        }
    };

    let zone_response: ZonesV2Response = serde_json::from_value(response_value.clone())
        .expect("Failed to parse zone status response");

    let zone = zone_response.zones_v2;

    // Changed to use the new get_colored_zone_mode for zone status display
    let mode_text = get_colored_zone_mode(zone.mode);
    let temp_text = format_temp(zone.temp);
    let setpoint_text = format_temp(zone.setpoint);
    let damper_pos_text = format!("{}%", zone.damper_pos);
    let zone_type_text = get_zone_type_text(zone.zone_type);
    let batt_volt_text = get_battery_level_text(zone.batt_volt);
    let rf_signal_text = get_rf_signal_text(zone.rf_signal);
    let sensor_fault_text = get_sensor_fault_text(zone.sensor_fault); // Using new helper


    // Function to print a line with left-aligned label and right-aligned value,
    // accounting for invisible ANSI escape codes.
    let print_line = |label: &str, value: String| {
        let visible_value_len = get_visible_length(&value);
        let space_between_label_and_value = PADDING_WIDTH - LABEL_WIDTH - visible_value_len;

        println!(
            "║ {:<LABEL_WIDTH$}{}{} ║",
            label,
            " ".repeat(space_between_label_and_value),
            value
        );
    };


    print_line("Name:", crate::helpers::pretty_name(&zone.name).normal().to_string());
    print_line("Index:", zone.index.to_string().normal().to_string());
    print_line("Mode:", mode_text);
    print_line("Current Temperature:", format!("{}°C", temp_text).cyan().to_string());
    print_line("Setpoint:", format!("{}°C", setpoint_text).normal().to_string());
    print_line("Damper Position:", damper_pos_text.normal().to_string());
    print_line("Zone Type:", zone_type_text.normal().to_string());
    print_line("Sensor Type:", zone.sens_type.to_string().normal().to_string());
    print_line("Max Air:", format!("{}%", zone.max_air).normal().to_string());
    print_line("Min Air:", format!("{}%", zone.min_air).normal().to_string());
    print_line("Constant:", zone.constant.to_string().normal().to_string());
    print_line("Constant Air:", zone.constant_a.to_string().normal().to_string());
    print_line("Master:", zone.master.to_string().normal().to_string());
    print_line("Damper Fault:", zone.damper_fault.to_string().normal().to_string());
    print_line("Sensor Fault:", sensor_fault_text);
    print_line("Damper Skip:", zone.damper_skip.to_string().normal().to_string());
    print_line("Isense:", zone.isense.to_string().normal().to_string());
    print_line("Calibration:", format!("{:+.1}°C", zone.calibration as f32 / 10.0).normal().to_string());
    print_line("RF Signal:", rf_signal_text);
    print_line("Battery:", batt_volt_text);
    print_line("Area:", zone.area.to_string().normal().to_string());
    print_line("Bypass:", zone.bypass.to_string().normal().to_string());
    print_line("Balance Max:", format!("{}%", zone.balance_max).normal().to_string());
    print_line("Balance Min:", format!("{}%", zone.balance_min).normal().to_string());


    println!("╚{}╝", "═".repeat(BOX_WIDTH));

    unsafe {
        if constants::VERBOSE {
            println!("Full ZonesV2Response: {:#?}", response_value);
        }
    }
}

pub fn get_zone_temperature(client: &Client, zone_name: &str) {
    let (zone_index, zone_label) = find_zone_or_exit(client, zone_name);
    let zone_name = zone_label.as_str();

    let query_data = json!({ "iZoneV2Request": { "Type": 2, "No": zone_index, "No1": 0 } });

    const BOX_WIDTH_TEMP: usize = 56; // Adjust based on example
    const PADDING_WIDTH_TEMP: usize = BOX_WIDTH_TEMP - 2;

    let response_value = match make_query_request(client, query_data) {
        Ok(val) => val,
        Err(e) => {
            eprintln!("{}", format!("Error querying zone temperature: {}", e).red());
            crate::helpers::exit_with_usage();
        }
    };

    let zone_response: ZonesV2Response = serde_json::from_value(response_value)
        .expect("Failed to parse zone temperature response");

    let temp_text = format_temp(zone_response.zones_v2.temp);

    // Capitalize the first letter of zone_name for the header, and keep the rest as is
    let capitalized_zone_name_for_header = {
        let mut chars = zone_name.chars();
        match chars.next() {
            None => String::new(),
            Some(f) => f.to_uppercase().collect::<String>() + chars.as_str(),
        }
    };

    println!("╔{}╗", "═".repeat(BOX_WIDTH_TEMP));
    // Corrected the named argument for padding_width
    println!("║ {:^width$} ║", format!("Zone Temperature: {}", capitalized_zone_name_for_header), width = PADDING_WIDTH_TEMP);
    println!("╠{}╣", "═".repeat(BOX_WIDTH_TEMP));

    let message = format!("Temperature in {}: {}°C", capitalized_zone_name_for_header, temp_text.cyan());
    // Corrected the named argument for padding_width
    let visible_message_length = get_visible_length(&message);
    let spaces_needed = PADDING_WIDTH_TEMP - visible_message_length;
    println!("║ {}{}{} ║", message, " ".repeat(spaces_needed), "");
    println!("╚{}╝", "═".repeat(BOX_WIDTH_TEMP));
}


// Zone configuration commands

/// Fetch a zone's current status from the controller (exits on failure).
fn fetch_zone(client: &Client, zone_index: u8) -> crate::models::ZonesV2 {
    let query_data = json!({ "iZoneV2Request": { "Type": 2, "No": zone_index, "No1": 0 } });
    let response_value = make_query_request(client, query_data).unwrap_or_else(|e| {
        eprintln!("{}", format!("Error querying zone {}: {}", zone_index, e).red());
        crate::helpers::exit_with_usage();
    });
    match serde_json::from_value::<crate::models::ZonesV2Response>(response_value) {
        Ok(r) => r.zones_v2,
        Err(e) => {
            eprintln!("{}", format!("Error parsing zone {}: {}", zone_index, e).red());
            crate::helpers::exit_with_usage();
        }
    }
}

pub fn set_zone_balance_max(client: &Client, zone_name: &str, max: u8) {
    let (zone_index, zone_label) = find_zone_or_exit(client, zone_name);
    let zone_name = zone_label.as_str();

    if max > 100 || max % 5 != 0 {
        eprintln!("{}", "Error: BalanceMax must be 0-100 in steps of 5%".red());
        crate::helpers::exit_with_usage();
    }
    let current_min = fetch_zone(client, zone_index).balance_min;
    if max <= current_min {
        eprintln!("{}", format!("Error: BalanceMax ({}%) must be greater than the zone's BalanceMin ({}%).", max, current_min).red());
        crate::helpers::exit_with_usage();
    }

    const BOX_WIDTH: usize = 70;
    const PADDING_WIDTH: usize = BOX_WIDTH - 2;

    let command_data = json!({"BalanceMax": {"Index": zone_index, "Max": max}});
    make_command_request(client, command_data)
        .expect(&format!("Failed to set BalanceMax for zone '{}'", zone_name));

    println!("╔{}╗", "═".repeat(BOX_WIDTH));
    println!("║ {:^padding_width$} ║", "Zone Configuration", padding_width = PADDING_WIDTH);
    println!("╠{}╣", "═".repeat(BOX_WIDTH));
    let message = format!("Zone '{}' BalanceMax set to {}%.", zone_name.green(), max.to_string().green());
    let visible_message_length = get_visible_length(&message);
    let spaces_needed = PADDING_WIDTH.saturating_sub(visible_message_length);
    println!("║ {}{}{} ║", message, " ".repeat(spaces_needed), "");
    println!("╚{}╝", "═".repeat(BOX_WIDTH));
}

pub fn set_zone_balance_min(client: &Client, zone_name: &str, min: u8) {
    let (zone_index, zone_label) = find_zone_or_exit(client, zone_name);
    let zone_name = zone_label.as_str();

    if min > 100 || min % 5 != 0 {
        eprintln!("{}", "Error: BalanceMin must be 0-100 in steps of 5%".red());
        crate::helpers::exit_with_usage();
    }
    let current_max = fetch_zone(client, zone_index).balance_max;
    if min >= current_max {
        eprintln!("{}", format!("Error: BalanceMin ({}%) must be less than the zone's BalanceMax ({}%).", min, current_max).red());
        crate::helpers::exit_with_usage();
    }

    const BOX_WIDTH: usize = 70;
    const PADDING_WIDTH: usize = BOX_WIDTH - 2;

    let command_data = json!({"BalanceMin": {"Index": zone_index, "Min": min}});
    make_command_request(client, command_data)
        .expect(&format!("Failed to set BalanceMin for zone '{}'", zone_name));

    println!("╔{}╗", "═".repeat(BOX_WIDTH));
    println!("║ {:^padding_width$} ║", "Zone Configuration", padding_width = PADDING_WIDTH);
    println!("╠{}╣", "═".repeat(BOX_WIDTH));
    let message = format!("Zone '{}' BalanceMin set to {}%.", zone_name.green(), min.to_string().green());
    let visible_message_length = get_visible_length(&message);
    let spaces_needed = PADDING_WIDTH.saturating_sub(visible_message_length);
    println!("║ {}{}{} ║", message, " ".repeat(spaces_needed), "");
    println!("╚{}╝", "═".repeat(BOX_WIDTH));
}

pub fn set_zone_damper_skip(client: &Client, zone_name: &str, skip: bool) {
    let (zone_index, zone_label) = find_zone_or_exit(client, zone_name);
    let zone_name = zone_label.as_str();

    const BOX_WIDTH: usize = 70;
    const PADDING_WIDTH: usize = BOX_WIDTH - 2;

    let skip_val = if skip { 1 } else { 0 };
    let command_data = json!({"DamperSkip": {"Index": zone_index, "Skip": skip_val}});
    make_command_request(client, command_data)
        .expect(&format!("Failed to set DamperSkip for zone '{}'", zone_name));

    println!("╔{}╗", "═".repeat(BOX_WIDTH));
    println!("║ {:^padding_width$} ║", "Zone Configuration", padding_width = PADDING_WIDTH);
    println!("╠{}╣", "═".repeat(BOX_WIDTH));
    let skip_text = if skip { "enabled".red() } else { "disabled".green() };
    let message = format!("Zone '{}' DamperSkip {}.", zone_name.green(), skip_text);
    let visible_message_length = get_visible_length(&message);
    let spaces_needed = PADDING_WIDTH.saturating_sub(visible_message_length);
    println!("║ {}{}{} ║", message, " ".repeat(spaces_needed), "");
    println!("╚{}╝", "═".repeat(BOX_WIDTH));
}

pub fn set_zone_sensor_calibration(client: &Client, zone_name: &str, calibrate: i8) {
    let (zone_index, zone_label) = find_zone_or_exit(client, zone_name);
    let zone_name = zone_label.as_str();

    if calibrate < -50 || calibrate > 50 {
        eprintln!("{}", "Error: Calibration must be between -5.0°C and +5.0°C (-50 to 50)".red());
        crate::helpers::exit_with_usage();
    }

    const BOX_WIDTH: usize = 70;
    const PADDING_WIDTH: usize = BOX_WIDTH - 2;

    let command_data = json!({"SensorCalib": {"Index": zone_index, "Calibrate": calibrate}});
    make_command_request(client, command_data)
        .expect(&format!("Failed to set sensor calibration for zone '{}'", zone_name));

    println!("╔{}╗", "═".repeat(BOX_WIDTH));
    println!("║ {:^padding_width$} ║", "Zone Configuration", padding_width = PADDING_WIDTH);
    println!("╠{}╣", "═".repeat(BOX_WIDTH));
    let calibrate_val = (calibrate as f32) / 10.0;
    let message = format!("Zone '{}' sensor calibration set to {}°C.", zone_name.green(), format!("{:+.1}", calibrate_val).green());
    let visible_message_length = get_visible_length(&message);
    let spaces_needed = PADDING_WIDTH.saturating_sub(visible_message_length);
    println!("║ {}{}{} ║", message, " ".repeat(spaces_needed), "");
    println!("╚{}╝", "═".repeat(BOX_WIDTH));
}

pub fn set_zone_bypass(client: &Client, zone_name: &str, bypass: bool) {
    let (zone_index, zone_label) = find_zone_or_exit(client, zone_name);
    let zone_name = zone_label.as_str();

    const BOX_WIDTH: usize = 70;
    const PADDING_WIDTH: usize = BOX_WIDTH - 2;

    let bypass_val = if bypass { 1 } else { 0 };
    let command_data = json!({"ZoneBypass": {"Index": zone_index, "Bypass": bypass_val}});
    make_command_request(client, command_data)
        .expect(&format!("Failed to set bypass for zone '{}'", zone_name));

    println!("╔{}╗", "═".repeat(BOX_WIDTH));
    println!("║ {:^padding_width$} ║", "Zone Configuration", padding_width = PADDING_WIDTH);
    println!("╠{}╣", "═".repeat(BOX_WIDTH));
    let bypass_text = if bypass { "enabled".yellow() } else { "disabled".green() };
    let message = format!("Zone '{}' bypass {}.", zone_name.green(), bypass_text);
    let visible_message_length = get_visible_length(&message);
    let spaces_needed = PADDING_WIDTH.saturating_sub(visible_message_length);
    println!("║ {}{}{} ║", message, " ".repeat(spaces_needed), "");
    println!("╚{}╝", "═".repeat(BOX_WIDTH));
}

pub fn set_zone_area(client: &Client, zone_name: &str, area: u8) {
    let (zone_index, zone_label) = find_zone_or_exit(client, zone_name);
    let zone_name = zone_label.as_str();

    if area < 1 {
        eprintln!("{}", "Error: Area must be at least 1 m²".red());
        crate::helpers::exit_with_usage();
    }

    const BOX_WIDTH: usize = 70;
    const PADDING_WIDTH: usize = BOX_WIDTH - 2;

    let command_data = json!({"ZoneArea": {"Index": zone_index, "Area": area}});
    make_command_request(client, command_data)
        .expect(&format!("Failed to set area for zone '{}'", zone_name));

    println!("╔{}╗", "═".repeat(BOX_WIDTH));
    println!("║ {:^padding_width$} ║", "Zone Configuration", padding_width = PADDING_WIDTH);
    println!("╠{}╣", "═".repeat(BOX_WIDTH));
    let message = format!("Zone '{}' area set to {} m².", zone_name.green(), area.to_string().green());
    let visible_message_length = get_visible_length(&message);
    let spaces_needed = PADDING_WIDTH.saturating_sub(visible_message_length);
    println!("║ {}{}{} ║", message, " ".repeat(spaces_needed), "");
    println!("╚{}╝", "═".repeat(BOX_WIDTH));
}

pub fn get_all_zones_summary(client: &Client) {


    // Column widths for the summary table (visible characters)


    const IDX_COL_WIDTH: usize = 4;
    const NAME_COL_WIDTH: usize = 15;


    const MODE_COL_WIDTH: usize = 10;


    const TEMP_COL_WIDTH: usize = 10;


    const SETPOINT_COL_WIDTH: usize = 10;


    const MIN_AIR_COL_WIDTH: usize = 10;


    const MAX_AIR_COL_WIDTH: usize = 10;


    const STATUS_COL_WIDTH: usize = 20; // reduced to make room for the Idx column





    // Header definition


    let header = format!(


        "{:<IDX_COL_WIDTH$} {:<NAME_COL_WIDTH$} {:<MODE_COL_WIDTH$} {:<TEMP_COL_WIDTH$} {:<SETPOINT_COL_WIDTH$} {:<MIN_AIR_COL_WIDTH$} {:<MAX_AIR_COL_WIDTH$} {:<STATUS_COL_WIDTH$}",


        "IDX", "ZONE", "MODE", "TEMP", "SETPOINT", "MIN AIR", "MAX AIR", "STATUS"


    );





    let total_width = IDX_COL_WIDTH + 1 + NAME_COL_WIDTH + 1 + MODE_COL_WIDTH + 1 + TEMP_COL_WIDTH + 1 + SETPOINT_COL_WIDTH + 1 + MIN_AIR_COL_WIDTH + 1 + MAX_AIR_COL_WIDTH + 1 + STATUS_COL_WIDTH;





    println!("╔{}╗", "═".repeat(total_width + 2));


    println!("║ {:^width$} ║", "ZONE SUMMARY", width = total_width);


    println!("╠{}╣", "═".repeat(total_width + 2));


    println!("║ {} ║", header);


    println!("╠{}╣", "═".repeat(total_width + 2));





    // Fetch all zone data first


    let mut zones_data: Vec<crate::models::ZonesV2> = Vec::new(); // Store ZonesV2 structs





    let zone_count = match zone_count(client) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("{}", e.red());
            crate::helpers::exit_with_usage();
        }
    };
    for zone_index in 0..zone_count {
        let zone_name = format!("Zone {}", zone_index);


        let query_data = json!({ "iZoneV2Request": { "Type": 2, "No": zone_index, "No1": 0 } });





        // Using make_query_request and handling its Result


        let response_value = match make_query_request(client, query_data) {


            Ok(val) => val,


            Err(e) => {


                let error_message = format!("{:<NAME_COL_WIDTH$} ERROR: {}", zone_name, e);


                println!("║ {:<width$} ║", error_message.red(), width = total_width + get_visible_length(&error_message.red().to_string()) - error_message.len());


                continue;


            }


        };





        let zones_v2_response: ZonesV2Response =


            match serde_json::from_value(response_value.clone()) {


                Ok(z) => z,


                Err(e) => {


                    let error_message = format!("{:<NAME_COL_WIDTH$} ERROR: {}", zone_name, e);


                    println!("║ {:<width$} ║", error_message.red(), width = total_width + get_visible_length(&error_message.red().to_string()) - error_message.len());


                    continue;


                }


            };


        zones_data.push(zones_v2_response.zones_v2);


    }





    // Sort zones alphabetically by name


    zones_data.sort_by(|a, b| a.name.cmp(&b.name));





    // Now iterate through the sorted zones to print the summary


    for zone in &zones_data {


        let zone_name_display = crate::helpers::pretty_name(&zone.name);


        let zone_mode_text = get_colored_zone_mode(zone.mode);


        let temp_text = format!("{}°C", format_temp(zone.temp));


        let setpoint_text = format!("{}°C", format_temp(zone.setpoint));


        // DmpPos isn't a live reading on all systems (often a fixed 50), so show the min-air setting instead.
        let min_air_text = format!("{}%", zone.min_air);


        let max_air_text = format!("{}%", zone.max_air);





        let mut status_parts = Vec::new();


        if zone.damper_fault == 1 {


            status_parts.push("DmpFlt".red().to_string());


        }


        if zone.sensor_fault == 1 {


            status_parts.push("Sensor Fault".red().to_string());


        }


        if zone.batt_volt == 2 { // BatteryLevel_e: 0 = Full, 1 = Half, 2 = Empty


            status_parts.push("LowBatt".red().to_string());


        }





        let status_text = if status_parts.is_empty() {


            "Ok".green().to_string()


        } else {


            status_parts.join(" ")


        };





        let line = format!(


            "{:<idx_col_width$} {:<name_col_width$} {:<mode_col_width$} {:<temp_col_width$} {:<setpoint_col_width$} {:<min_air_col_width$} {:<max_air_col_width$} {:<status_col_width$}",


            zone.index,


            zone_name_display,


            zone_mode_text,


            temp_text,


            setpoint_text,


            min_air_text,


            max_air_text,


            status_text,


            idx_col_width = IDX_COL_WIDTH,


            name_col_width = NAME_COL_WIDTH,


            mode_col_width = MODE_COL_WIDTH + zone_mode_text.chars().count() - get_visible_length(&zone_mode_text),


            temp_col_width = TEMP_COL_WIDTH + temp_text.chars().count() - get_visible_length(&temp_text),


            setpoint_col_width = SETPOINT_COL_WIDTH + setpoint_text.chars().count() - get_visible_length(&setpoint_text),


            min_air_col_width = MIN_AIR_COL_WIDTH + min_air_text.chars().count() - get_visible_length(&min_air_text),


            max_air_col_width = MAX_AIR_COL_WIDTH + max_air_text.chars().count() - get_visible_length(&max_air_text),


            status_col_width = STATUS_COL_WIDTH + status_text.chars().count() - get_visible_length(&status_text),


        );


        println!("║ {} ║", line);


    }


    println!("╚{}╝", "═".repeat(total_width + 2));


    unsafe {


        if constants::VERBOSE {


            // Reconstruct all_zones_responses to ensure sorted output if VERBOSE is true


            let sorted_all_zones_responses: Vec<Value> = zones_data.iter().map(|z| serde_json::to_value(&z).unwrap()).collect();


            println!("{}", serde_json::to_string_pretty(&sorted_all_zones_responses).unwrap());


        }


    }


}
#[cfg(test)]
mod zone_name_tests {
    use super::{squash, words};

    #[test]
    fn name_words() {
        assert_eq!(words("Kid's Den"), vec!["kids", "den"]);
        assert_eq!(words("Lounge/Dining"), vec!["lounge", "dining"]);
        assert_eq!(words("Spare_Room"), vec!["spare", "room"]);
        assert_eq!(words("  Work - Room "), vec!["work", "room"]);
    }

    #[test]
    fn names_match_loosely() {
        assert_eq!(squash("Master Bed"), "masterbed");
        assert_eq!(squash("master_bed"), "masterbed");
        assert_eq!(squash(" MASTER-BED "), "masterbed");
        assert_eq!(squash("Kitchen 2"), "kitchen2");
    }
}
