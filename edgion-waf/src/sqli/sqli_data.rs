// This module includes the pinned, checked-in SQL data.

// The committed table is pinned to libinjection-go v0.3.2.
include!("generated_data.rs");

// Helper for getting character type
pub fn get_char_type(ch: u8) -> CharType {
    CHAR_MAP[ch as usize]
}
