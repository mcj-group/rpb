#![allow(dead_code)]
// ============================================================================
// This code is part of RPB.
// ----------------------------------------------------------------------------
// MIT License
//
// Copyright (c) 2023-present Javad Abdi, Mark C. Jeffrey
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.
// ============================================================================


#[path ="mod.rs"] mod isort;
#[path ="../macros.rs"] mod macros;
#[path ="../../common/io.rs"] mod io;

use std::time::Duration;
use io::{integer_tokens, parse_integers, write_slice_to_file_seq};

define_args!(
    Algs::PARRADIX,
    (bits, usize, 0)
);

define_algs!(
    (PARRADIX, "parradix")
);

pub fn run(
    alg: Algs,
    rounds: usize,
    g: &[u32],
    bits: usize
) -> (Vec<u32>, Duration)
{
    let f = match alg {
        Algs::PARRADIX => isort::parallel_radix_sort::int_sort,
    };

    #[cfg(feature = "AW_safe")]
    eprintln!("Warning: AW_safe does not cover counting-sort scatter writes.");
    time_loop("isort", rounds, Duration::from_secs(1), || {
        let mut result = Vec::new();
        f(g, bits, &mut result);
        result
    })
}

fn main() {
    init!();

    let args = Args::parse();
    let text = std::fs::read_to_string(&args.ifname).expect("cannot read input file");
    let tokens = integer_tokens(&text);
    let tokens = io::copy_input(&tokens);
    let arr = parse_integers(&tokens);
    let (r, d) = run(args.algorithm, args.rounds, &arr, args.bits);

    finalize!(
        args,
        r,
        d,
        write_slice_to_file_seq(&r, args.ofname)
    );
}
