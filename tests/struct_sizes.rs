// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Compares the size of each structure of the C header with the one of the library, in a C
//! program, `struct_sizes.c`.
#![cfg(any(target_os = "linux", target_os = "macos"))]
#![allow(unsafe_code)]
mod support;

#[test]
fn the_structures_of_the_header_have_the_sizes_of_the_library() {
    let mut count = 0;
    // SAFETY: `count` is writable, and the sizes are `count` integers in static memory.
    let sizes = unsafe {
        let sizes = luxoutput::abi::lux_struct_sizes(&mut count);
        std::slice::from_raw_parts(sizes, count)
    };
    let sizes: Vec<String> = sizes.iter().map(u32::to_string).collect();
    support::run_c_program("struct_sizes", &[], &sizes);
}
