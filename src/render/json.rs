use crate::doctor::DoctorReport;
use crate::types::{DiscoverReport, Report, SessionReport, StatusReport};

pub fn print_json(report: &Report) {
    match serde_json::to_string_pretty(report) {
        Ok(json) => println!("{json}"),
        Err(e) => eprintln!("[tokemon] Error serializing report: {e}"),
    }
}

pub fn print_sessions_json(report: &SessionReport) {
    match serde_json::to_string_pretty(report) {
        Ok(json) => println!("{json}"),
        Err(e) => eprintln!("[tokemon] Error serializing sessions: {e}"),
    }
}

pub fn print_status_json(status: &StatusReport) {
    match serde_json::to_string_pretty(status) {
        Ok(json) => println!("{json}"),
        Err(e) => eprintln!("[tokemon] Error serializing status: {e}"),
    }
}

pub fn print_discover_json(report: &DiscoverReport) {
    match serde_json::to_string_pretty(report) {
        Ok(json) => println!("{json}"),
        Err(e) => eprintln!("[tokemon] Error serializing discover report: {e}"),
    }
}

pub fn print_doctor_json(report: &DoctorReport) {
    match serde_json::to_string_pretty(report) {
        Ok(json) => println!("{json}"),
        Err(e) => eprintln!("[tokemon] Error serializing doctor report: {e}"),
    }
}
