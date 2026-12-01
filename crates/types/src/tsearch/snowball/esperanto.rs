//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_esperanto.c`
//! by `crates/types/tools/snowball_gen.py`; do not edit.
#![allow(
    non_upper_case_globals,
    non_snake_case,
    unused_mut,
    unused_variables,
    unused_assignments,
    unused_labels,
    unused_parens,
    unreachable_code,
    dead_code,
    clippy::all
)]

use super::*;

#[derive(Default)]
pub struct Local {}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 2] = [196, 137];
static S_1: [u8; 2] = [196, 157];
static S_2: [u8; 2] = [196, 165];
static S_3: [u8; 2] = [196, 181];
static S_4: [u8; 2] = [197, 157];
static S_5: [u8; 2] = [197, 173];
static S_6: [u8; 1] = [97];
static S_7: [u8; 1] = [101];
static S_8: [u8; 1] = [105];
static S_9: [u8; 1] = [111];
static S_10: [u8; 1] = [117];
static S_11: [u8; 2] = [115, 116];
static S_12: [u8; 1] = [101];
static S_13: [u8; 1] = [97];
static S_14: [u8; 2] = [117, 110];
static S_15: [u8; 1] = [117];
static S_16: [u8; 3] = [97, 197, 173];
static S_17: [u8; 1] = [111];
static S_0_1: [u8; 1] = [45];
static S_0_2: [u8; 2] = [99, 120];
static S_0_3: [u8; 2] = [103, 120];
static S_0_4: [u8; 2] = [104, 120];
static S_0_5: [u8; 2] = [106, 120];
static S_0_6: [u8; 1] = [113];
static S_0_7: [u8; 2] = [115, 120];
static S_0_8: [u8; 2] = [117, 120];
static S_0_9: [u8; 1] = [119];
static S_0_10: [u8; 1] = [120];
static S_0_11: [u8; 1] = [121];
static S_0_12: [u8; 2] = [195, 161];
static S_0_13: [u8; 2] = [195, 169];
static S_0_14: [u8; 2] = [195, 173];
static S_0_15: [u8; 2] = [195, 179];
static S_0_16: [u8; 2] = [195, 186];
static S_1_0: [u8; 2] = [97, 115];
static S_1_1: [u8; 1] = [105];
static S_1_2: [u8; 2] = [105, 115];
static S_1_3: [u8; 2] = [111, 115];
static S_1_4: [u8; 1] = [117];
static S_1_5: [u8; 2] = [117, 115];
static S_2_0: [u8; 2] = [99, 105];
static S_2_1: [u8; 2] = [103, 105];
static S_2_2: [u8; 2] = [104, 105];
static S_2_3: [u8; 2] = [108, 105];
static S_2_4: [u8; 3] = [105, 108, 105];
static S_2_5: [u8; 4] = [197, 157, 108, 105];
static S_2_6: [u8; 2] = [109, 105];
static S_2_7: [u8; 2] = [110, 105];
static S_2_8: [u8; 3] = [111, 110, 105];
static S_2_9: [u8; 2] = [114, 105];
static S_2_10: [u8; 2] = [115, 105];
static S_2_11: [u8; 2] = [118, 105];
static S_2_12: [u8; 3] = [105, 118, 105];
static S_2_13: [u8; 3] = [196, 157, 105];
static S_2_14: [u8; 3] = [197, 157, 105];
static S_2_15: [u8; 4] = [105, 197, 157, 105];
static S_2_16: [u8; 6] = [109, 97, 108, 197, 157, 105];
static S_3_0: [u8; 3] = [97, 109, 98];
static S_3_1: [u8; 4] = [98, 97, 108, 100];
static S_3_2: [u8; 7] = [109, 97, 108, 98, 97, 108, 100];
static S_3_3: [u8; 4] = [109, 111, 114, 103];
static S_3_4: [u8; 8] = [112, 111, 115, 116, 109, 111, 114, 103];
static S_3_5: [u8; 3] = [97, 100, 105];
static S_3_6: [u8; 4] = [104, 111, 100, 105];
static S_3_7: [u8; 3] = [97, 110, 107];
static S_3_8: [u8; 5] = [196, 137, 105, 114, 107];
static S_3_9: [u8; 8] = [116, 117, 116, 196, 137, 105, 114, 107];
static S_3_10: [u8; 5] = [112, 114, 101, 115, 107];
static S_3_11: [u8; 5] = [97, 108, 109, 101, 110];
static S_3_12: [u8; 4] = [97, 112, 101, 110];
static S_3_13: [u8; 4] = [104, 105, 101, 114];
static S_3_14: [u8; 10] = [97, 110, 116, 97, 197, 173, 104, 105, 101, 114];
static S_3_15: [u8; 5] = [109, 97, 108, 103, 114];
static S_3_16: [u8; 5] = [97, 110, 107, 111, 114];
static S_3_17: [u8; 5] = [107, 111, 110, 116, 114];
static S_3_18: [u8; 6] = [97, 110, 115, 116, 97, 116];
static S_3_19: [u8; 4] = [107, 118, 97, 122];
static S_4_0: [u8; 4] = [97, 108, 105, 117];
static S_4_1: [u8; 3] = [117, 110, 117];
static S_5_0: [u8; 3] = [97, 104, 97];
static S_5_1: [u8; 4] = [104, 97, 104, 97];
static S_5_2: [u8; 8] = [104, 97, 108, 101, 108, 117, 106, 97];
static S_5_3: [u8; 4] = [104, 111, 108, 97];
static S_5_4: [u8; 6] = [104, 111, 115, 97, 110, 97];
static S_5_5: [u8; 6] = [109, 97, 108, 116, 114, 97];
static S_5_6: [u8; 4] = [104, 117, 114, 97];
static S_5_7: [u8; 6] = [196, 165, 97, 196, 165, 97];
static S_5_8: [u8; 4] = [101, 107, 100, 101];
static S_5_9: [u8; 4] = [101, 108, 100, 101];
static S_5_10: [u8; 5] = [100, 105, 115, 100, 101];
static S_5_11: [u8; 3] = [101, 104, 101];
static S_5_12: [u8; 6] = [109, 97, 108, 116, 114, 101];
static S_5_13: [u8; 9] = [100, 105, 114, 108, 105, 100, 105, 100, 105];
static S_5_14: [u8; 6] = [109, 97, 108, 112, 108, 105];
static S_5_15: [u8; 6] = [109, 97, 108, 196, 137, 105];
static S_5_16: [u8; 6] = [109, 97, 108, 107, 97, 106];
static S_5_17: [u8; 4] = [97, 109, 101, 110];
static S_5_18: [u8; 5] = [116, 97, 109, 101, 110];
static S_5_19: [u8; 3] = [111, 104, 111];
static S_5_20: [u8; 6] = [109, 97, 108, 116, 114, 111];
static S_5_21: [u8; 5] = [109, 105, 110, 117, 115];
static S_5_22: [u8; 3] = [117, 104, 117];
static S_5_23: [u8; 3] = [109, 117, 117];
static S_6_0: [u8; 3] = [116, 114, 105];
static S_6_1: [u8; 2] = [100, 117];
static S_6_2: [u8; 3] = [117, 110, 117];
static S_7_0: [u8; 3] = [100, 101, 107];
static S_7_1: [u8; 4] = [99, 101, 110, 116];
static S_8_0: [u8; 1] = [107];
static S_8_1: [u8; 4] = [107, 101, 108, 107];
static S_8_2: [u8; 3] = [110, 101, 110];
static S_8_3: [u8; 1] = [116];
static S_8_4: [u8; 4] = [109, 117, 108, 116];
static S_8_5: [u8; 4] = [115, 97, 109, 116];
static S_8_6: [u8; 2] = [196, 137];
static S_9_0: [u8; 1] = [97];
static S_9_1: [u8; 1] = [101];
static S_9_2: [u8; 1] = [105];
static S_9_3: [u8; 1] = [106];
static S_9_4: [u8; 2] = [97, 106];
static S_9_5: [u8; 2] = [111, 106];
static S_9_6: [u8; 1] = [110];
static S_9_7: [u8; 2] = [97, 110];
static S_9_8: [u8; 2] = [101, 110];
static S_9_9: [u8; 2] = [106, 110];
static S_9_10: [u8; 3] = [97, 106, 110];
static S_9_11: [u8; 3] = [111, 106, 110];
static S_9_12: [u8; 2] = [111, 110];
static S_9_13: [u8; 1] = [111];
static S_9_14: [u8; 2] = [97, 115];
static S_9_15: [u8; 2] = [105, 115];
static S_9_16: [u8; 2] = [111, 115];
static S_9_17: [u8; 2] = [117, 115];
static S_9_18: [u8; 1] = [117];
static G_VOWEL: [u8; 3] = [17, 65, 16];
static G_AOU: [u8; 3] = [1, 64, 16];
static G_DIGIT: [u8; 2] = [255, 3];
static A_0: [Among; 17] = [
    Among {
        s: &[],
        substring_i: 0,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: -1,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_0_2,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_3,
        substring_i: -3,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_4,
        substring_i: -4,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_0_5,
        substring_i: -5,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_0_6,
        substring_i: -6,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_0_7,
        substring_i: -7,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_0_8,
        substring_i: -8,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_0_9,
        substring_i: -9,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_0_10,
        substring_i: -10,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_0_11,
        substring_i: -11,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_0_12,
        substring_i: -12,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_0_13,
        substring_i: -13,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_0_14,
        substring_i: -14,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_0_15,
        substring_i: -15,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_0_16,
        substring_i: -16,
        result: 11,
        function: 0,
    },
];
static A_1: [Among; 6] = [
    Among {
        s: &S_1_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_2,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_5,
        substring_i: -1,
        result: -1,
        function: 0,
    },
];
static A_2: [Among; 17] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_4,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_5,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_8,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_9,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_10,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_11,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_12,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_13,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_14,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_15,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_16,
        substring_i: -2,
        result: -1,
        function: 0,
    },
];
static A_3: [Among; 20] = [
    Among {
        s: &S_3_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_2,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_4,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_8,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_9,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_10,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_11,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_12,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_13,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_14,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_15,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_16,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_17,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_18,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_19,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_4: [Among; 2] = [
    Among {
        s: &S_4_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_4_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_5: [Among; 24] = [
    Among {
        s: &S_5_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_1,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_8,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_9,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_10,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_11,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_12,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_13,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_14,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_15,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_16,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_17,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_18,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_19,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_20,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_21,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_22,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_23,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_6: [Among; 3] = [
    Among {
        s: &S_6_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_7: [Among; 2] = [
    Among {
        s: &S_7_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_7_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_8: [Among; 7] = [
    Among {
        s: &S_8_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_8_1,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_8_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_8_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_8_4,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_8_5,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_8_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_9: [Among; 19] = [
    Among {
        s: &S_9_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_4,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_5,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_7,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_8,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_9,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_10,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_11,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_12,
        substring_i: -6,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_13,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_14,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_15,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_16,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_17,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_18,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];

fn r_canonical_form(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut b_foreign: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    b_foreign = 0;
    'l1: loop {
        v_1 = z.c;
        z.bra = z.c;
        among_var = find_among(z, &A_0, None);
        z.ket = z.c;
        'lab0: {
            'l2: {
                match among_var {
                    1 => {
                        {
                            ret = slice_from_s(z, 2, &S_0);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    2 => {
                        {
                            ret = slice_from_s(z, 2, &S_1);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    3 => {
                        {
                            ret = slice_from_s(z, 2, &S_2);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    4 => {
                        {
                            ret = slice_from_s(z, 2, &S_3);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    5 => {
                        {
                            ret = slice_from_s(z, 2, &S_4);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    6 => {
                        {
                            ret = slice_from_s(z, 2, &S_5);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    7 => {
                        {
                            ret = slice_from_s(z, 1, &S_6);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        b_foreign = 1;
                        break 'l2;
                    }
                    8 => {
                        {
                            ret = slice_from_s(z, 1, &S_7);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        b_foreign = 1;
                        break 'l2;
                    }
                    9 => {
                        {
                            ret = slice_from_s(z, 1, &S_8);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        b_foreign = 1;
                        break 'l2;
                    }
                    10 => {
                        {
                            ret = slice_from_s(z, 1, &S_9);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        b_foreign = 1;
                        break 'l2;
                    }
                    11 => {
                        {
                            ret = slice_from_s(z, 1, &S_10);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        b_foreign = 1;
                        break 'l2;
                    }
                    12 => {
                        b_foreign = 1;
                        break 'l2;
                    }
                    13 => {
                        b_foreign = 0;
                        break 'l2;
                    }
                    14 => {
                        {
                            ret = skip_utf8(&z.p, z.c, z.l, 1);
                            if (ret < 0) {
                                break 'lab0;
                            }
                            z.c = ret;
                        }
                        break 'l2;
                    }
                    _ => {}
                }
            }
            continue 'l1;
        }
        z.c = v_1;
        break 'l1;
    }
    return (!(b_foreign != 0) as i32);
}

fn r_initial_apostrophe(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.bra = z.c;
    if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 39)) {
        return 0;
    }
    z.c += 1;
    z.ket = z.c;
    if !(eq_s(z, 2, &S_11) != 0) {
        return 0;
    }
    if (((z.c >= z.l) || (((z.p[(z.c + 0) as usize] as i32) >> 5) != 3))
        || !(((2130434 >> ((z.p[(z.c + 0) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    if !(find_among(z, &A_1, None) != 0) {
        return 0;
    }
    if (z.c < z.l) {
        return 0;
    }
    {
        ret = slice_from_s(z, 1, &S_12);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_pronoun(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    z.ket = z.c;
    {
        v_1 = (z.l - z.c);
        'lab0: {
            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 110)) {
                z.c = (z.l - v_1);
                break 'lab0;
            }
            z.c -= 1;
        }
    }
    z.bra = z.c;
    if (((z.c - 1) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 105)) {
        return 0;
    }
    if !(find_among_b(z, &A_2, None) != 0) {
        return 0;
    }
    'l1: loop {
        v_2 = (z.l - z.c);
        'lab1: {
            if (z.c > z.lb) {
                break 'lab1;
            }
            break 'l1;
        }
        z.c = (z.l - v_2);
        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 45)) {
            return 0;
        }
        z.c -= 1;
        break 'l1;
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_final_apostrophe(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    z.ket = z.c;
    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 39)) {
        return 0;
    }
    z.c -= 1;
    z.bra = z.c;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 108)) {
                break 'lab0;
            }
            z.c -= 1;
            if (z.c > z.lb) {
                break 'lab0;
            }
            {
                ret = slice_from_s(z, 1, &S_13);
                if (ret < 0) {
                    return ret;
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        'lab1: {
            if !(eq_s_b(z, 2, &S_14) != 0) {
                break 'lab1;
            }
            if (z.c > z.lb) {
                break 'lab1;
            }
            {
                ret = slice_from_s(z, 1, &S_15);
                if (ret < 0) {
                    return ret;
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        'lab2: {
            if ((((z.c - 2) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                || !(((68438676 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
            {
                break 'lab2;
            }
            if !(find_among_b(z, &A_3, None) != 0) {
                break 'lab2;
            }
            'l2: loop {
                v_2 = (z.l - z.c);
                'lab3: {
                    if (z.c > z.lb) {
                        break 'lab3;
                    }
                    break 'l2;
                }
                z.c = (z.l - v_2);
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 45)) {
                    break 'lab2;
                }
                z.c -= 1;
                break 'l2;
            }
            {
                ret = slice_from_s(z, 3, &S_16);
                if (ret < 0) {
                    return ret;
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        {
            ret = slice_from_s(z, 1, &S_17);
            if (ret < 0) {
                return ret;
            }
        }
        break 'l1;
    }
    return 1;
}

fn r_ujn_suffix(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    z.ket = z.c;
    {
        v_1 = (z.l - z.c);
        'lab0: {
            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 110)) {
                z.c = (z.l - v_1);
                break 'lab0;
            }
            z.c -= 1;
        }
    }
    {
        v_2 = (z.l - z.c);
        'lab1: {
            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 106)) {
                z.c = (z.l - v_2);
                break 'lab1;
            }
            z.c -= 1;
        }
    }
    z.bra = z.c;
    if (((z.c - 2) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 117)) {
        return 0;
    }
    if !(find_among_b(z, &A_4, None) != 0) {
        return 0;
    }
    'l1: loop {
        v_3 = (z.l - z.c);
        'lab2: {
            if (z.c > z.lb) {
                break 'lab2;
            }
            break 'l1;
        }
        z.c = (z.l - v_3);
        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 45)) {
            return 0;
        }
        z.c -= 1;
        break 'l1;
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_uninflected(z: &mut Z) -> i32 {
    let mut v_1: i32 = 0;
    if ((((z.c - 2) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((2672162 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    if !(find_among_b(z, &A_5, None) != 0) {
        return 0;
    }
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            if (z.c > z.lb) {
                break 'lab0;
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 45)) {
            return 0;
        }
        z.c -= 1;
        break 'l1;
    }
    return 1;
}

fn r_merged_numeral(z: &mut Z) -> i32 {
    if (((z.c - 1) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 105) && ((z.p[(z.c - 1) as usize] as i32) != 117)))
    {
        return 0;
    }
    if !(find_among_b(z, &A_6, None) != 0) {
        return 0;
    }
    if (((z.c - 2) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 107) && ((z.p[(z.c - 1) as usize] as i32) != 116)))
    {
        return 0;
    }
    return ((find_among_b(z, &A_7, None) != 0) as i32);
}

fn r_correlative(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    z.ket = z.c;
    z.bra = z.c;
    {
        v_1 = (z.l - z.c);
        'l1: loop {
            v_2 = (z.l - z.c);
            {
                v_3 = (z.l - z.c);
                'lab1: {
                    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 110)) {
                        z.c = (z.l - v_3);
                        break 'lab1;
                    }
                    z.c -= 1;
                }
            }
            z.bra = z.c;
            'lab0: {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 101)) {
                    break 'lab0;
                }
                z.c -= 1;
                break 'l1;
            }
            z.c = (z.l - v_2);
            {
                v_4 = (z.l - z.c);
                'lab2: {
                    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 110)) {
                        z.c = (z.l - v_4);
                        break 'lab2;
                    }
                    z.c -= 1;
                }
            }
            {
                v_5 = (z.l - z.c);
                'lab3: {
                    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 106)) {
                        z.c = (z.l - v_5);
                        break 'lab3;
                    }
                    z.c -= 1;
                }
            }
            z.bra = z.c;
            if (in_grouping_b_u(z, &G_AOU, 97, 117, 0) != 0) {
                return 0;
            }
            break 'l1;
        }
        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 105)) {
            return 0;
        }
        z.c -= 1;
        {
            v_6 = (z.l - z.c);
            'lab4: {
                if !(find_among_b(z, &A_8, None) != 0) {
                    z.c = (z.l - v_6);
                    break 'lab4;
                }
            }
        }
        'l2: loop {
            v_7 = (z.l - z.c);
            'lab5: {
                if (z.c > z.lb) {
                    break 'lab5;
                }
                break 'l2;
            }
            z.c = (z.l - v_7);
            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 45)) {
                return 0;
            }
            z.c -= 1;
            break 'l2;
        }
        z.c = (z.l - v_1);
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_long_word(z: &mut Z) -> i32 {
    let mut i: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            {
                i = 2;
                'l2: while (i > 0) {
                    {
                        ret = out_grouping_b_u(z, &G_VOWEL, 97, 117, 1);
                        if (ret < 0) {
                            break 'lab0;
                        }
                        z.c -= ret;
                    }
                    i -= 1;
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        'lab1: {
            'l3: loop {
                'lab2: {
                    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 45)) {
                        break 'lab2;
                    }
                    z.c -= 1;
                    break 'l3;
                }
                {
                    ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                    if (ret < 0) {
                        break 'lab1;
                    }
                    z.c = ret;
                }
            }
            {
                ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                if (ret < 0) {
                    break 'lab1;
                }
                z.c = ret;
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        {
            ret = out_grouping_b_u(z, &G_DIGIT, 48, 57, 1);
            if (ret < 0) {
                return 0;
            }
            z.c -= ret;
        }
        break 'l1;
    }
    return 1;
}

fn r_standard_suffix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    z.ket = z.c;
    if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((2672162 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_9, None);
    if !(among_var != 0) {
        return 0;
    }
    'l1: {
        match among_var {
            1 => {
                {
                    v_1 = (z.l - z.c);
                    'l2: loop {
                        v_2 = (z.l - z.c);
                        'lab0: {
                            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 45)) {
                                break 'lab0;
                            }
                            z.c -= 1;
                            break 'l2;
                        }
                        z.c = (z.l - v_2);
                        if (in_grouping_b_u(z, &G_DIGIT, 48, 57, 0) != 0) {
                            return 0;
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                }
                break 'l1;
            }
            _ => {}
        }
    }
    {
        v_3 = (z.l - z.c);
        'lab1: {
            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 45)) {
                z.c = (z.l - v_3);
                break 'lab1;
            }
            z.c -= 1;
        }
    }
    z.bra = z.c;
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

pub fn stem(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    let mut v_8: i32 = 0;
    let mut v_9: i32 = 0;
    {
        v_1 = z.c;
        {
            ret = r_canonical_form(z);
            if (ret <= 0) {
                return ret;
            }
        }
        z.c = v_1;
    }
    {
        v_2 = z.c;
        {
            ret = r_initial_apostrophe(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_2;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        v_3 = (z.l - z.c);
        'lab0: {
            {
                ret = r_pronoun(z);
                if (ret == 0) {
                    break 'lab0;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            return 0;
        }
        z.c = (z.l - v_3);
    }
    {
        v_4 = (z.l - z.c);
        {
            ret = r_final_apostrophe(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_4);
    }
    {
        v_5 = (z.l - z.c);
        'lab1: {
            {
                ret = r_correlative(z);
                if (ret == 0) {
                    break 'lab1;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            return 0;
        }
        z.c = (z.l - v_5);
    }
    {
        v_6 = (z.l - z.c);
        'lab2: {
            {
                ret = r_uninflected(z);
                if (ret == 0) {
                    break 'lab2;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            return 0;
        }
        z.c = (z.l - v_6);
    }
    {
        v_7 = (z.l - z.c);
        'lab3: {
            {
                ret = r_merged_numeral(z);
                if (ret == 0) {
                    break 'lab3;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            return 0;
        }
        z.c = (z.l - v_7);
    }
    {
        v_8 = (z.l - z.c);
        'lab4: {
            {
                ret = r_ujn_suffix(z);
                if (ret == 0) {
                    break 'lab4;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            return 0;
        }
        z.c = (z.l - v_8);
    }
    {
        v_9 = (z.l - z.c);
        {
            ret = r_long_word(z);
            if (ret <= 0) {
                return ret;
            }
        }
        z.c = (z.l - v_9);
    }
    {
        ret = r_standard_suffix(z);
        if (ret <= 0) {
            return ret;
        }
    }
    z.c = z.lb;
    return 1;
}
