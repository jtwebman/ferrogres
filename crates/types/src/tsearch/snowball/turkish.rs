//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_turkish.c`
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
pub struct Local {
    pub b_continue_stemming_noun_suffixes: i32,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 2] = [196, 177];
static S_1: [u8; 2] = [195, 182];
static S_2: [u8; 2] = [195, 188];
static S_3: [u8; 2] = [107, 105];
static S_4: [u8; 3] = [107, 101, 110];
static S_5: [u8; 1] = [112];
static S_6: [u8; 2] = [195, 167];
static S_7: [u8; 1] = [116];
static S_8: [u8; 1] = [107];
static S_9: [u8; 2] = [196, 177];
static S_10: [u8; 2] = [196, 177];
static S_11: [u8; 1] = [105];
static S_12: [u8; 1] = [117];
static S_13: [u8; 2] = [195, 182];
static S_14: [u8; 2] = [195, 188];
static S_15: [u8; 2] = [195, 188];
static S_16: [u8; 2] = [97, 100];
static S_17: [u8; 3] = [115, 111, 121];
static S_0_0: [u8; 1] = [109];
static S_0_1: [u8; 1] = [110];
static S_0_2: [u8; 3] = [109, 105, 122];
static S_0_3: [u8; 3] = [110, 105, 122];
static S_0_4: [u8; 3] = [109, 117, 122];
static S_0_5: [u8; 3] = [110, 117, 122];
static S_0_6: [u8; 4] = [109, 196, 177, 122];
static S_0_7: [u8; 4] = [110, 196, 177, 122];
static S_0_8: [u8; 4] = [109, 195, 188, 122];
static S_0_9: [u8; 4] = [110, 195, 188, 122];
static S_1_0: [u8; 4] = [108, 101, 114, 105];
static S_1_1: [u8; 5] = [108, 97, 114, 196, 177];
static S_2_0: [u8; 2] = [110, 105];
static S_2_1: [u8; 2] = [110, 117];
static S_2_2: [u8; 3] = [110, 196, 177];
static S_2_3: [u8; 3] = [110, 195, 188];
static S_3_0: [u8; 2] = [105, 110];
static S_3_1: [u8; 2] = [117, 110];
static S_3_2: [u8; 3] = [196, 177, 110];
static S_3_3: [u8; 3] = [195, 188, 110];
static S_5_0: [u8; 2] = [110, 97];
static S_5_1: [u8; 2] = [110, 101];
static S_6_0: [u8; 2] = [100, 97];
static S_6_1: [u8; 2] = [116, 97];
static S_6_2: [u8; 2] = [100, 101];
static S_6_3: [u8; 2] = [116, 101];
static S_7_0: [u8; 3] = [110, 100, 97];
static S_7_1: [u8; 3] = [110, 100, 101];
static S_8_0: [u8; 3] = [100, 97, 110];
static S_8_1: [u8; 3] = [116, 97, 110];
static S_8_2: [u8; 3] = [100, 101, 110];
static S_8_3: [u8; 3] = [116, 101, 110];
static S_9_0: [u8; 4] = [110, 100, 97, 110];
static S_9_1: [u8; 4] = [110, 100, 101, 110];
static S_10_0: [u8; 2] = [108, 97];
static S_10_1: [u8; 2] = [108, 101];
static S_11_0: [u8; 2] = [99, 97];
static S_11_1: [u8; 2] = [99, 101];
static S_12_0: [u8; 2] = [105, 109];
static S_12_1: [u8; 2] = [117, 109];
static S_12_2: [u8; 3] = [196, 177, 109];
static S_12_3: [u8; 3] = [195, 188, 109];
static S_13_0: [u8; 3] = [115, 105, 110];
static S_13_1: [u8; 3] = [115, 117, 110];
static S_13_2: [u8; 4] = [115, 196, 177, 110];
static S_13_3: [u8; 4] = [115, 195, 188, 110];
static S_14_0: [u8; 2] = [105, 122];
static S_14_1: [u8; 2] = [117, 122];
static S_14_2: [u8; 3] = [196, 177, 122];
static S_14_3: [u8; 3] = [195, 188, 122];
static S_15_0: [u8; 5] = [115, 105, 110, 105, 122];
static S_15_1: [u8; 5] = [115, 117, 110, 117, 122];
static S_15_2: [u8; 7] = [115, 196, 177, 110, 196, 177, 122];
static S_15_3: [u8; 7] = [115, 195, 188, 110, 195, 188, 122];
static S_16_0: [u8; 3] = [108, 97, 114];
static S_16_1: [u8; 3] = [108, 101, 114];
static S_17_0: [u8; 3] = [110, 105, 122];
static S_17_1: [u8; 3] = [110, 117, 122];
static S_17_2: [u8; 4] = [110, 196, 177, 122];
static S_17_3: [u8; 4] = [110, 195, 188, 122];
static S_18_0: [u8; 3] = [100, 105, 114];
static S_18_1: [u8; 3] = [116, 105, 114];
static S_18_2: [u8; 3] = [100, 117, 114];
static S_18_3: [u8; 3] = [116, 117, 114];
static S_18_4: [u8; 4] = [100, 196, 177, 114];
static S_18_5: [u8; 4] = [116, 196, 177, 114];
static S_18_6: [u8; 4] = [100, 195, 188, 114];
static S_18_7: [u8; 4] = [116, 195, 188, 114];
static S_19_0: [u8; 7] = [99, 97, 115, 196, 177, 110, 97];
static S_19_1: [u8; 6] = [99, 101, 115, 105, 110, 101];
static S_20_0: [u8; 2] = [100, 105];
static S_20_1: [u8; 2] = [116, 105];
static S_20_2: [u8; 3] = [100, 105, 107];
static S_20_3: [u8; 3] = [116, 105, 107];
static S_20_4: [u8; 3] = [100, 117, 107];
static S_20_5: [u8; 3] = [116, 117, 107];
static S_20_6: [u8; 4] = [100, 196, 177, 107];
static S_20_7: [u8; 4] = [116, 196, 177, 107];
static S_20_8: [u8; 4] = [100, 195, 188, 107];
static S_20_9: [u8; 4] = [116, 195, 188, 107];
static S_20_10: [u8; 3] = [100, 105, 109];
static S_20_11: [u8; 3] = [116, 105, 109];
static S_20_12: [u8; 3] = [100, 117, 109];
static S_20_13: [u8; 3] = [116, 117, 109];
static S_20_14: [u8; 4] = [100, 196, 177, 109];
static S_20_15: [u8; 4] = [116, 196, 177, 109];
static S_20_16: [u8; 4] = [100, 195, 188, 109];
static S_20_17: [u8; 4] = [116, 195, 188, 109];
static S_20_18: [u8; 3] = [100, 105, 110];
static S_20_19: [u8; 3] = [116, 105, 110];
static S_20_20: [u8; 3] = [100, 117, 110];
static S_20_21: [u8; 3] = [116, 117, 110];
static S_20_22: [u8; 4] = [100, 196, 177, 110];
static S_20_23: [u8; 4] = [116, 196, 177, 110];
static S_20_24: [u8; 4] = [100, 195, 188, 110];
static S_20_25: [u8; 4] = [116, 195, 188, 110];
static S_20_26: [u8; 2] = [100, 117];
static S_20_27: [u8; 2] = [116, 117];
static S_20_28: [u8; 3] = [100, 196, 177];
static S_20_29: [u8; 3] = [116, 196, 177];
static S_20_30: [u8; 3] = [100, 195, 188];
static S_20_31: [u8; 3] = [116, 195, 188];
static S_21_0: [u8; 2] = [115, 97];
static S_21_1: [u8; 2] = [115, 101];
static S_21_2: [u8; 3] = [115, 97, 107];
static S_21_3: [u8; 3] = [115, 101, 107];
static S_21_4: [u8; 3] = [115, 97, 109];
static S_21_5: [u8; 3] = [115, 101, 109];
static S_21_6: [u8; 3] = [115, 97, 110];
static S_21_7: [u8; 3] = [115, 101, 110];
static S_22_0: [u8; 4] = [109, 105, 197, 159];
static S_22_1: [u8; 4] = [109, 117, 197, 159];
static S_22_2: [u8; 5] = [109, 196, 177, 197, 159];
static S_22_3: [u8; 5] = [109, 195, 188, 197, 159];
static S_23_0: [u8; 1] = [98];
static S_23_1: [u8; 1] = [99];
static S_23_2: [u8; 1] = [100];
static S_23_3: [u8; 2] = [196, 159];
static G_VOWEL: [u8; 27] = [
    17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32, 8, 0, 0, 0, 0, 0, 0, 1,
];
static G_U: [u8; 26] = [
    1, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 1,
];
static G_VOWEL1: [u8; 27] = [
    1, 64, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
];
static G_VOWEL2: [u8; 19] = [17, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 130];
static G_VOWEL3: [u8; 27] = [
    1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
];
static G_VOWEL4: [u8; 1] = [17];
static G_VOWEL5: [u8; 1] = [65];
static G_VOWEL6: [u8; 1] = [65];
static A_0: [Among; 10] = [
    Among {
        s: &S_0_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_8,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_9,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_1: [Among; 2] = [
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
];
static A_2: [Among; 4] = [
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
];
static A_3: [Among; 4] = [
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
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_5: [Among; 2] = [
    Among {
        s: &S_5_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_6: [Among; 4] = [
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
    Among {
        s: &S_6_3,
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
static A_8: [Among; 4] = [
    Among {
        s: &S_8_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_8_1,
        substring_i: 0,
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
];
static A_9: [Among; 2] = [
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
];
static A_10: [Among; 2] = [
    Among {
        s: &S_10_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_10_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_11: [Among; 2] = [
    Among {
        s: &S_11_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_11_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_12: [Among; 4] = [
    Among {
        s: &S_12_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_12_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_12_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_12_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_13: [Among; 4] = [
    Among {
        s: &S_13_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_13_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_13_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_13_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_14: [Among; 4] = [
    Among {
        s: &S_14_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_14_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_14_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_14_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_15: [Among; 4] = [
    Among {
        s: &S_15_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_15_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_15_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_15_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_16: [Among; 2] = [
    Among {
        s: &S_16_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_16_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_17: [Among; 4] = [
    Among {
        s: &S_17_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_17_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_17_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_17_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_18: [Among; 8] = [
    Among {
        s: &S_18_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_18_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_18_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_18_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_18_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_18_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_18_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_18_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_19: [Among; 2] = [
    Among {
        s: &S_19_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_19_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_20: [Among; 32] = [
    Among {
        s: &S_20_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_8,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_9,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_10,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_11,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_12,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_13,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_14,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_15,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_16,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_17,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_18,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_19,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_20,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_21,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_22,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_23,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_24,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_25,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_26,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_27,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_28,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_29,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_30,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_20_31,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_21: [Among; 8] = [
    Among {
        s: &S_21_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_21_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_21_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_21_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_21_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_21_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_21_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_21_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_22: [Among; 4] = [
    Among {
        s: &S_22_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_22_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_22_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_22_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_23: [Among; 4] = [
    Among {
        s: &S_23_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_23_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_23_2,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_23_3,
        substring_i: 0,
        result: 4,
        function: 0,
    },
];

fn r_check_vowel_harmony(z: &mut Z) -> i32 {
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        v_1 = (z.l - z.c);
        if (out_grouping_b_u(z, &G_VOWEL, 97, 305, 1) < 0) {
            return 0;
        }
        'l1: loop {
            v_2 = (z.l - z.c);
            'lab0: {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 97)) {
                    break 'lab0;
                }
                z.c -= 1;
                if (out_grouping_b_u(z, &G_VOWEL1, 97, 305, 1) < 0) {
                    break 'lab0;
                }
                break 'l1;
            }
            z.c = (z.l - v_2);
            'lab1: {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 101)) {
                    break 'lab1;
                }
                z.c -= 1;
                if (out_grouping_b_u(z, &G_VOWEL2, 101, 252, 1) < 0) {
                    break 'lab1;
                }
                break 'l1;
            }
            z.c = (z.l - v_2);
            'lab2: {
                if !(eq_s_b(z, 2, &S_0) != 0) {
                    break 'lab2;
                }
                if (out_grouping_b_u(z, &G_VOWEL3, 97, 305, 1) < 0) {
                    break 'lab2;
                }
                break 'l1;
            }
            z.c = (z.l - v_2);
            'lab3: {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 105)) {
                    break 'lab3;
                }
                z.c -= 1;
                if (out_grouping_b_u(z, &G_VOWEL4, 101, 105, 1) < 0) {
                    break 'lab3;
                }
                break 'l1;
            }
            z.c = (z.l - v_2);
            'lab4: {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 111)) {
                    break 'lab4;
                }
                z.c -= 1;
                if (out_grouping_b_u(z, &G_VOWEL5, 111, 117, 1) < 0) {
                    break 'lab4;
                }
                break 'l1;
            }
            z.c = (z.l - v_2);
            'lab5: {
                if !(eq_s_b(z, 2, &S_1) != 0) {
                    break 'lab5;
                }
                if (out_grouping_b_u(z, &G_VOWEL6, 246, 252, 1) < 0) {
                    break 'lab5;
                }
                break 'l1;
            }
            z.c = (z.l - v_2);
            'lab6: {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 117)) {
                    break 'lab6;
                }
                z.c -= 1;
                if (out_grouping_b_u(z, &G_VOWEL5, 111, 117, 1) < 0) {
                    break 'lab6;
                }
                break 'l1;
            }
            z.c = (z.l - v_2);
            if !(eq_s_b(z, 2, &S_2) != 0) {
                return 0;
            }
            if (out_grouping_b_u(z, &G_VOWEL6, 246, 252, 1) < 0) {
                return 0;
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
    }
    return 1;
}

fn r_mark_suffix_with_optional_n_consonant(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 110)) {
                break 'lab0;
            }
            z.c -= 1;
            {
                v_2 = (z.l - z.c);
                if (in_grouping_b_u(z, &G_VOWEL, 97, 305, 0) != 0) {
                    break 'lab0;
                }
                z.c = (z.l - v_2);
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        {
            v_3 = (z.l - z.c);
            'lab1: {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 110)) {
                    break 'lab1;
                }
                z.c -= 1;
                return 0;
            }
            z.c = (z.l - v_3);
        }
        {
            v_4 = (z.l - z.c);
            {
                ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                if (ret < 0) {
                    return 0;
                }
                z.c = ret;
            }
            if (in_grouping_b_u(z, &G_VOWEL, 97, 305, 0) != 0) {
                return 0;
            }
            z.c = (z.l - v_4);
        }
        break 'l1;
    }
    return 1;
}

fn r_mark_suffix_with_optional_s_consonant(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 115)) {
                break 'lab0;
            }
            z.c -= 1;
            {
                v_2 = (z.l - z.c);
                if (in_grouping_b_u(z, &G_VOWEL, 97, 305, 0) != 0) {
                    break 'lab0;
                }
                z.c = (z.l - v_2);
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        {
            v_3 = (z.l - z.c);
            'lab1: {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 115)) {
                    break 'lab1;
                }
                z.c -= 1;
                return 0;
            }
            z.c = (z.l - v_3);
        }
        {
            v_4 = (z.l - z.c);
            {
                ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                if (ret < 0) {
                    return 0;
                }
                z.c = ret;
            }
            if (in_grouping_b_u(z, &G_VOWEL, 97, 305, 0) != 0) {
                return 0;
            }
            z.c = (z.l - v_4);
        }
        break 'l1;
    }
    return 1;
}

fn r_mark_suffix_with_optional_y_consonant(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 121)) {
                break 'lab0;
            }
            z.c -= 1;
            {
                v_2 = (z.l - z.c);
                if (in_grouping_b_u(z, &G_VOWEL, 97, 305, 0) != 0) {
                    break 'lab0;
                }
                z.c = (z.l - v_2);
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        {
            v_3 = (z.l - z.c);
            'lab1: {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 121)) {
                    break 'lab1;
                }
                z.c -= 1;
                return 0;
            }
            z.c = (z.l - v_3);
        }
        {
            v_4 = (z.l - z.c);
            {
                ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                if (ret < 0) {
                    return 0;
                }
                z.c = ret;
            }
            if (in_grouping_b_u(z, &G_VOWEL, 97, 305, 0) != 0) {
                return 0;
            }
            z.c = (z.l - v_4);
        }
        break 'l1;
    }
    return 1;
}

fn r_mark_suffix_with_optional_U_vowel(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            if (in_grouping_b_u(z, &G_U, 105, 305, 0) != 0) {
                break 'lab0;
            }
            {
                v_2 = (z.l - z.c);
                if (out_grouping_b_u(z, &G_VOWEL, 97, 305, 0) != 0) {
                    break 'lab0;
                }
                z.c = (z.l - v_2);
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        {
            v_3 = (z.l - z.c);
            'lab1: {
                if (in_grouping_b_u(z, &G_U, 105, 305, 0) != 0) {
                    break 'lab1;
                }
                return 0;
            }
            z.c = (z.l - v_3);
        }
        {
            v_4 = (z.l - z.c);
            {
                ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                if (ret < 0) {
                    return 0;
                }
                z.c = ret;
            }
            if (out_grouping_b_u(z, &G_VOWEL, 97, 305, 0) != 0) {
                return 0;
            }
            z.c = (z.l - v_4);
        }
        break 'l1;
    }
    return 1;
}

fn r_mark_possessives(z: &mut Z) -> i32 {
    if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((67133440 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    if !(find_among_b(z, &A_0, None) != 0) {
        return 0;
    }
    return r_mark_suffix_with_optional_U_vowel(z);
}

fn r_mark_sU(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (in_grouping_b_u(z, &G_U, 105, 305, 0) != 0) {
        return 0;
    }
    return r_mark_suffix_with_optional_s_consonant(z);
}

fn r_mark_lArI(z: &mut Z) -> i32 {
    if (((z.c - 3) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 105) && ((z.p[(z.c - 1) as usize] as i32) != 177)))
    {
        return 0;
    }
    return ((find_among_b(z, &A_1, None) != 0) as i32);
}

fn r_mark_yU(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (in_grouping_b_u(z, &G_U, 105, 305, 0) != 0) {
        return 0;
    }
    return r_mark_suffix_with_optional_y_consonant(z);
}

fn r_mark_nU(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    return ((find_among_b(z, &A_2, None) != 0) as i32);
}

fn r_mark_nUn(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (((z.c - 1) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 110)) {
        return 0;
    }
    if !(find_among_b(z, &A_3, None) != 0) {
        return 0;
    }
    return r_mark_suffix_with_optional_n_consonant(z);
}

fn r_mark_yA(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if ((z.c <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 97) && ((z.p[(z.c - 1) as usize] as i32) != 101)))
    {
        return 0;
    }
    z.c -= 1;
    return r_mark_suffix_with_optional_y_consonant(z);
}

fn r_mark_nA(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (((z.c - 1) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 97) && ((z.p[(z.c - 1) as usize] as i32) != 101)))
    {
        return 0;
    }
    return ((find_among_b(z, &A_5, None) != 0) as i32);
}

fn r_mark_DA(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (((z.c - 1) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 97) && ((z.p[(z.c - 1) as usize] as i32) != 101)))
    {
        return 0;
    }
    return ((find_among_b(z, &A_6, None) != 0) as i32);
}

fn r_mark_ndA(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (((z.c - 2) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 97) && ((z.p[(z.c - 1) as usize] as i32) != 101)))
    {
        return 0;
    }
    return ((find_among_b(z, &A_7, None) != 0) as i32);
}

fn r_mark_DAn(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (((z.c - 2) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 110)) {
        return 0;
    }
    return ((find_among_b(z, &A_8, None) != 0) as i32);
}

fn r_mark_ndAn(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (((z.c - 3) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 110)) {
        return 0;
    }
    return ((find_among_b(z, &A_9, None) != 0) as i32);
}

fn r_mark_ylA(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (((z.c - 1) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 97) && ((z.p[(z.c - 1) as usize] as i32) != 101)))
    {
        return 0;
    }
    if !(find_among_b(z, &A_10, None) != 0) {
        return 0;
    }
    return r_mark_suffix_with_optional_y_consonant(z);
}

fn r_mark_ki(z: &mut Z) -> i32 {
    return eq_s_b(z, 2, &S_3);
}

fn r_mark_ncA(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (((z.c - 1) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 97) && ((z.p[(z.c - 1) as usize] as i32) != 101)))
    {
        return 0;
    }
    if !(find_among_b(z, &A_11, None) != 0) {
        return 0;
    }
    return r_mark_suffix_with_optional_n_consonant(z);
}

fn r_mark_yUm(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (((z.c - 1) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 109)) {
        return 0;
    }
    if !(find_among_b(z, &A_12, None) != 0) {
        return 0;
    }
    return r_mark_suffix_with_optional_y_consonant(z);
}

fn r_mark_sUn(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (((z.c - 2) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 110)) {
        return 0;
    }
    return ((find_among_b(z, &A_13, None) != 0) as i32);
}

fn r_mark_yUz(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (((z.c - 1) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 122)) {
        return 0;
    }
    if !(find_among_b(z, &A_14, None) != 0) {
        return 0;
    }
    return r_mark_suffix_with_optional_y_consonant(z);
}

fn r_mark_sUnUz(z: &mut Z) -> i32 {
    if (((z.c - 4) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 122)) {
        return 0;
    }
    return ((find_among_b(z, &A_15, None) != 0) as i32);
}

fn r_mark_lAr(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (((z.c - 2) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 114)) {
        return 0;
    }
    return ((find_among_b(z, &A_16, None) != 0) as i32);
}

fn r_mark_nUz(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (((z.c - 2) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 122)) {
        return 0;
    }
    return ((find_among_b(z, &A_17, None) != 0) as i32);
}

fn r_mark_DUr(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (((z.c - 2) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 114)) {
        return 0;
    }
    return ((find_among_b(z, &A_18, None) != 0) as i32);
}

fn r_mark_cAsInA(z: &mut Z) -> i32 {
    if (((z.c - 5) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 97) && ((z.p[(z.c - 1) as usize] as i32) != 101)))
    {
        return 0;
    }
    return ((find_among_b(z, &A_19, None) != 0) as i32);
}

fn r_mark_yDU(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if !(find_among_b(z, &A_20, None) != 0) {
        return 0;
    }
    return r_mark_suffix_with_optional_y_consonant(z);
}

fn r_mark_ysA(z: &mut Z) -> i32 {
    if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((26658 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    if !(find_among_b(z, &A_21, None) != 0) {
        return 0;
    }
    return r_mark_suffix_with_optional_y_consonant(z);
}

fn r_mark_ymUs_(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_check_vowel_harmony(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if (((z.c - 3) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 159)) {
        return 0;
    }
    if !(find_among_b(z, &A_22, None) != 0) {
        return 0;
    }
    return r_mark_suffix_with_optional_y_consonant(z);
}

fn r_mark_yken(z: &mut Z) -> i32 {
    if !(eq_s_b(z, 3, &S_4) != 0) {
        return 0;
    }
    return r_mark_suffix_with_optional_y_consonant(z);
}

fn r_stem_nominal_verb_suffixes(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_10: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    let mut v_8: i32 = 0;
    let mut v_9: i32 = 0;
    z.ket = z.c;
    z.x.b_continue_stemming_noun_suffixes = 1;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            'l2: loop {
                v_2 = (z.l - z.c);
                'lab1: {
                    {
                        ret = r_mark_ymUs_(z);
                        if (ret == 0) {
                            break 'lab1;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l2;
                }
                z.c = (z.l - v_2);
                'lab2: {
                    {
                        ret = r_mark_yDU(z);
                        if (ret == 0) {
                            break 'lab2;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l2;
                }
                z.c = (z.l - v_2);
                'lab3: {
                    {
                        ret = r_mark_ysA(z);
                        if (ret == 0) {
                            break 'lab3;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l2;
                }
                z.c = (z.l - v_2);
                {
                    ret = r_mark_yken(z);
                    if (ret == 0) {
                        break 'lab0;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l2;
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        'lab4: {
            {
                ret = r_mark_cAsInA(z);
                if (ret == 0) {
                    break 'lab4;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            'l3: loop {
                v_3 = (z.l - z.c);
                'lab5: {
                    {
                        ret = r_mark_sUnUz(z);
                        if (ret == 0) {
                            break 'lab5;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l3;
                }
                z.c = (z.l - v_3);
                'lab6: {
                    {
                        ret = r_mark_lAr(z);
                        if (ret == 0) {
                            break 'lab6;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l3;
                }
                z.c = (z.l - v_3);
                'lab7: {
                    {
                        ret = r_mark_yUm(z);
                        if (ret == 0) {
                            break 'lab7;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l3;
                }
                z.c = (z.l - v_3);
                'lab8: {
                    {
                        ret = r_mark_sUn(z);
                        if (ret == 0) {
                            break 'lab8;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l3;
                }
                z.c = (z.l - v_3);
                'lab9: {
                    {
                        ret = r_mark_yUz(z);
                        if (ret == 0) {
                            break 'lab9;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l3;
                }
                z.c = (z.l - v_3);
                break 'l3;
            }
            {
                ret = r_mark_ymUs_(z);
                if (ret == 0) {
                    break 'lab4;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        'lab10: {
            {
                ret = r_mark_lAr(z);
                if (ret == 0) {
                    break 'lab10;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            z.bra = z.c;
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
            {
                v_4 = (z.l - z.c);
                z.ket = z.c;
                'lab11: {
                    'l4: loop {
                        v_5 = (z.l - z.c);
                        'lab12: {
                            {
                                ret = r_mark_DUr(z);
                                if (ret == 0) {
                                    break 'lab12;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l4;
                        }
                        z.c = (z.l - v_5);
                        'lab13: {
                            {
                                ret = r_mark_yDU(z);
                                if (ret == 0) {
                                    break 'lab13;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l4;
                        }
                        z.c = (z.l - v_5);
                        'lab14: {
                            {
                                ret = r_mark_ysA(z);
                                if (ret == 0) {
                                    break 'lab14;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l4;
                        }
                        z.c = (z.l - v_5);
                        {
                            ret = r_mark_ymUs_(z);
                            if (ret == 0) {
                                z.c = (z.l - v_4);
                                break 'lab11;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l4;
                    }
                }
            }
            z.x.b_continue_stemming_noun_suffixes = 0;
            break 'l1;
        }
        z.c = (z.l - v_1);
        'lab15: {
            {
                ret = r_mark_nUz(z);
                if (ret == 0) {
                    break 'lab15;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            'l5: loop {
                v_6 = (z.l - z.c);
                'lab16: {
                    {
                        ret = r_mark_yDU(z);
                        if (ret == 0) {
                            break 'lab16;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l5;
                }
                z.c = (z.l - v_6);
                {
                    ret = r_mark_ysA(z);
                    if (ret == 0) {
                        break 'lab15;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l5;
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        'lab17: {
            'l6: loop {
                v_7 = (z.l - z.c);
                'lab18: {
                    {
                        ret = r_mark_sUnUz(z);
                        if (ret == 0) {
                            break 'lab18;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l6;
                }
                z.c = (z.l - v_7);
                'lab19: {
                    {
                        ret = r_mark_yUz(z);
                        if (ret == 0) {
                            break 'lab19;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l6;
                }
                z.c = (z.l - v_7);
                'lab20: {
                    {
                        ret = r_mark_sUn(z);
                        if (ret == 0) {
                            break 'lab20;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l6;
                }
                z.c = (z.l - v_7);
                {
                    ret = r_mark_yUm(z);
                    if (ret == 0) {
                        break 'lab17;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l6;
            }
            z.bra = z.c;
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
            {
                v_8 = (z.l - z.c);
                z.ket = z.c;
                'lab21: {
                    {
                        ret = r_mark_ymUs_(z);
                        if (ret == 0) {
                            z.c = (z.l - v_8);
                            break 'lab21;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        {
            ret = r_mark_DUr(z);
            if (ret <= 0) {
                return ret;
            }
        }
        z.bra = z.c;
        {
            ret = slice_del(z);
            if (ret < 0) {
                return ret;
            }
        }
        {
            v_9 = (z.l - z.c);
            z.ket = z.c;
            'l7: loop {
                v_10 = (z.l - z.c);
                'lab23: {
                    {
                        ret = r_mark_sUnUz(z);
                        if (ret == 0) {
                            break 'lab23;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l7;
                }
                z.c = (z.l - v_10);
                'lab24: {
                    {
                        ret = r_mark_lAr(z);
                        if (ret == 0) {
                            break 'lab24;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l7;
                }
                z.c = (z.l - v_10);
                'lab25: {
                    {
                        ret = r_mark_yUm(z);
                        if (ret == 0) {
                            break 'lab25;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l7;
                }
                z.c = (z.l - v_10);
                'lab26: {
                    {
                        ret = r_mark_sUn(z);
                        if (ret == 0) {
                            break 'lab26;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l7;
                }
                z.c = (z.l - v_10);
                'lab27: {
                    {
                        ret = r_mark_yUz(z);
                        if (ret == 0) {
                            break 'lab27;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l7;
                }
                z.c = (z.l - v_10);
                break 'l7;
            }
            'lab22: {
                {
                    ret = r_mark_ymUs_(z);
                    if (ret == 0) {
                        z.c = (z.l - v_9);
                        break 'lab22;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
            }
        }
        break 'l1;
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

fn r_stem_suffix_chain_before_ki(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_10: i32 = 0;
    let mut v_11: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    let mut v_8: i32 = 0;
    let mut v_9: i32 = 0;
    z.ket = z.c;
    {
        ret = r_mark_ki(z);
        if (ret <= 0) {
            return ret;
        }
    }
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            {
                ret = r_mark_DA(z);
                if (ret == 0) {
                    break 'lab0;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            z.bra = z.c;
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
            {
                v_2 = (z.l - z.c);
                z.ket = z.c;
                'lab1: {
                    'l2: loop {
                        v_3 = (z.l - z.c);
                        'lab2: {
                            {
                                ret = r_mark_lAr(z);
                                if (ret == 0) {
                                    break 'lab2;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            z.bra = z.c;
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            {
                                v_4 = (z.l - z.c);
                                'lab3: {
                                    {
                                        ret = r_stem_suffix_chain_before_ki(z);
                                        if (ret == 0) {
                                            z.c = (z.l - v_4);
                                            break 'lab3;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                }
                            }
                            break 'l2;
                        }
                        z.c = (z.l - v_3);
                        {
                            ret = r_mark_possessives(z);
                            if (ret == 0) {
                                z.c = (z.l - v_2);
                                break 'lab1;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        z.bra = z.c;
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            v_5 = (z.l - z.c);
                            z.ket = z.c;
                            'lab4: {
                                {
                                    ret = r_mark_lAr(z);
                                    if (ret == 0) {
                                        z.c = (z.l - v_5);
                                        break 'lab4;
                                    }
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                z.bra = z.c;
                                {
                                    ret = slice_del(z);
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                {
                                    ret = r_stem_suffix_chain_before_ki(z);
                                    if (ret == 0) {
                                        z.c = (z.l - v_5);
                                        break 'lab4;
                                    }
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                            }
                        }
                        break 'l2;
                    }
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        'lab5: {
            {
                ret = r_mark_nUn(z);
                if (ret == 0) {
                    break 'lab5;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            z.bra = z.c;
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
            {
                v_6 = (z.l - z.c);
                z.ket = z.c;
                'lab6: {
                    'l3: loop {
                        v_7 = (z.l - z.c);
                        'lab7: {
                            {
                                ret = r_mark_lArI(z);
                                if (ret == 0) {
                                    break 'lab7;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            z.bra = z.c;
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l3;
                        }
                        z.c = (z.l - v_7);
                        z.ket = z.c;
                        'lab8: {
                            'l4: loop {
                                v_8 = (z.l - z.c);
                                'lab9: {
                                    {
                                        ret = r_mark_possessives(z);
                                        if (ret == 0) {
                                            break 'lab9;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l4;
                                }
                                z.c = (z.l - v_8);
                                {
                                    ret = r_mark_sU(z);
                                    if (ret == 0) {
                                        break 'lab8;
                                    }
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                break 'l4;
                            }
                            z.bra = z.c;
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            {
                                v_9 = (z.l - z.c);
                                z.ket = z.c;
                                'lab10: {
                                    {
                                        ret = r_mark_lAr(z);
                                        if (ret == 0) {
                                            z.c = (z.l - v_9);
                                            break 'lab10;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    z.bra = z.c;
                                    {
                                        ret = slice_del(z);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    {
                                        ret = r_stem_suffix_chain_before_ki(z);
                                        if (ret == 0) {
                                            z.c = (z.l - v_9);
                                            break 'lab10;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                }
                            }
                            break 'l3;
                        }
                        z.c = (z.l - v_7);
                        {
                            ret = r_stem_suffix_chain_before_ki(z);
                            if (ret == 0) {
                                z.c = (z.l - v_6);
                                break 'lab6;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l3;
                    }
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        {
            ret = r_mark_ndA(z);
            if (ret <= 0) {
                return ret;
            }
        }
        'l5: loop {
            v_10 = (z.l - z.c);
            'lab11: {
                {
                    ret = r_mark_lArI(z);
                    if (ret == 0) {
                        break 'lab11;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                z.bra = z.c;
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l5;
            }
            z.c = (z.l - v_10);
            'lab12: {
                {
                    ret = r_mark_sU(z);
                    if (ret == 0) {
                        break 'lab12;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                z.bra = z.c;
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                {
                    v_11 = (z.l - z.c);
                    z.ket = z.c;
                    'lab13: {
                        {
                            ret = r_mark_lAr(z);
                            if (ret == 0) {
                                z.c = (z.l - v_11);
                                break 'lab13;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        z.bra = z.c;
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = r_stem_suffix_chain_before_ki(z);
                            if (ret == 0) {
                                z.c = (z.l - v_11);
                                break 'lab13;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                    }
                }
                break 'l5;
            }
            z.c = (z.l - v_10);
            {
                ret = r_stem_suffix_chain_before_ki(z);
                if (ret <= 0) {
                    return ret;
                }
            }
            break 'l5;
        }
        break 'l1;
    }
    return 1;
}

fn r_stem_noun_suffixes(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_10: i32 = 0;
    let mut v_11: i32 = 0;
    let mut v_12: i32 = 0;
    let mut v_13: i32 = 0;
    let mut v_14: i32 = 0;
    let mut v_15: i32 = 0;
    let mut v_16: i32 = 0;
    let mut v_17: i32 = 0;
    let mut v_18: i32 = 0;
    let mut v_19: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_20: i32 = 0;
    let mut v_21: i32 = 0;
    let mut v_22: i32 = 0;
    let mut v_23: i32 = 0;
    let mut v_24: i32 = 0;
    let mut v_25: i32 = 0;
    let mut v_26: i32 = 0;
    let mut v_27: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    let mut v_8: i32 = 0;
    let mut v_9: i32 = 0;
    'l1: loop {
        v_1 = (z.l - z.c);
        z.ket = z.c;
        'lab0: {
            {
                ret = r_mark_lAr(z);
                if (ret == 0) {
                    break 'lab0;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            z.bra = z.c;
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
            {
                v_2 = (z.l - z.c);
                'lab1: {
                    {
                        ret = r_stem_suffix_chain_before_ki(z);
                        if (ret == 0) {
                            z.c = (z.l - v_2);
                            break 'lab1;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        z.ket = z.c;
        'lab2: {
            {
                ret = r_mark_ncA(z);
                if (ret == 0) {
                    break 'lab2;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            z.bra = z.c;
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
            {
                v_3 = (z.l - z.c);
                'lab3: {
                    'l2: loop {
                        v_4 = (z.l - z.c);
                        z.ket = z.c;
                        'lab4: {
                            {
                                ret = r_mark_lArI(z);
                                if (ret == 0) {
                                    break 'lab4;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            z.bra = z.c;
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        z.c = (z.l - v_4);
                        z.ket = z.c;
                        'lab5: {
                            'l3: loop {
                                v_5 = (z.l - z.c);
                                'lab6: {
                                    {
                                        ret = r_mark_possessives(z);
                                        if (ret == 0) {
                                            break 'lab6;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                z.c = (z.l - v_5);
                                {
                                    ret = r_mark_sU(z);
                                    if (ret == 0) {
                                        break 'lab5;
                                    }
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                break 'l3;
                            }
                            z.bra = z.c;
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            {
                                v_6 = (z.l - z.c);
                                z.ket = z.c;
                                'lab7: {
                                    {
                                        ret = r_mark_lAr(z);
                                        if (ret == 0) {
                                            z.c = (z.l - v_6);
                                            break 'lab7;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    z.bra = z.c;
                                    {
                                        ret = slice_del(z);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    {
                                        ret = r_stem_suffix_chain_before_ki(z);
                                        if (ret == 0) {
                                            z.c = (z.l - v_6);
                                            break 'lab7;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                }
                            }
                            break 'l2;
                        }
                        z.c = (z.l - v_4);
                        z.ket = z.c;
                        {
                            ret = r_mark_lAr(z);
                            if (ret == 0) {
                                z.c = (z.l - v_3);
                                break 'lab3;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        z.bra = z.c;
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = r_stem_suffix_chain_before_ki(z);
                            if (ret == 0) {
                                z.c = (z.l - v_3);
                                break 'lab3;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        z.ket = z.c;
        'lab8: {
            'l4: loop {
                v_7 = (z.l - z.c);
                'lab9: {
                    {
                        ret = r_mark_ndA(z);
                        if (ret == 0) {
                            break 'lab9;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l4;
                }
                z.c = (z.l - v_7);
                {
                    ret = r_mark_nA(z);
                    if (ret == 0) {
                        break 'lab8;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l4;
            }
            'l5: loop {
                v_8 = (z.l - z.c);
                'lab10: {
                    {
                        ret = r_mark_lArI(z);
                        if (ret == 0) {
                            break 'lab10;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    z.bra = z.c;
                    {
                        ret = slice_del(z);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l5;
                }
                z.c = (z.l - v_8);
                'lab11: {
                    {
                        ret = r_mark_sU(z);
                        if (ret == 0) {
                            break 'lab11;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    z.bra = z.c;
                    {
                        ret = slice_del(z);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    {
                        v_9 = (z.l - z.c);
                        z.ket = z.c;
                        'lab12: {
                            {
                                ret = r_mark_lAr(z);
                                if (ret == 0) {
                                    z.c = (z.l - v_9);
                                    break 'lab12;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            z.bra = z.c;
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            {
                                ret = r_stem_suffix_chain_before_ki(z);
                                if (ret == 0) {
                                    z.c = (z.l - v_9);
                                    break 'lab12;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                        }
                    }
                    break 'l5;
                }
                z.c = (z.l - v_8);
                {
                    ret = r_stem_suffix_chain_before_ki(z);
                    if (ret == 0) {
                        break 'lab8;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l5;
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        z.ket = z.c;
        'lab13: {
            'l6: loop {
                v_10 = (z.l - z.c);
                'lab14: {
                    {
                        ret = r_mark_ndAn(z);
                        if (ret == 0) {
                            break 'lab14;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l6;
                }
                z.c = (z.l - v_10);
                {
                    ret = r_mark_nU(z);
                    if (ret == 0) {
                        break 'lab13;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l6;
            }
            'l7: loop {
                v_11 = (z.l - z.c);
                'lab15: {
                    {
                        ret = r_mark_sU(z);
                        if (ret == 0) {
                            break 'lab15;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    z.bra = z.c;
                    {
                        ret = slice_del(z);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    {
                        v_12 = (z.l - z.c);
                        z.ket = z.c;
                        'lab16: {
                            {
                                ret = r_mark_lAr(z);
                                if (ret == 0) {
                                    z.c = (z.l - v_12);
                                    break 'lab16;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            z.bra = z.c;
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            {
                                ret = r_stem_suffix_chain_before_ki(z);
                                if (ret == 0) {
                                    z.c = (z.l - v_12);
                                    break 'lab16;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                        }
                    }
                    break 'l7;
                }
                z.c = (z.l - v_11);
                {
                    ret = r_mark_lArI(z);
                    if (ret == 0) {
                        break 'lab13;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l7;
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        z.ket = z.c;
        'lab17: {
            {
                ret = r_mark_DAn(z);
                if (ret == 0) {
                    break 'lab17;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            z.bra = z.c;
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
            {
                v_13 = (z.l - z.c);
                z.ket = z.c;
                'lab18: {
                    'l8: loop {
                        v_14 = (z.l - z.c);
                        'lab19: {
                            {
                                ret = r_mark_possessives(z);
                                if (ret == 0) {
                                    break 'lab19;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            z.bra = z.c;
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            {
                                v_15 = (z.l - z.c);
                                z.ket = z.c;
                                'lab20: {
                                    {
                                        ret = r_mark_lAr(z);
                                        if (ret == 0) {
                                            z.c = (z.l - v_15);
                                            break 'lab20;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    z.bra = z.c;
                                    {
                                        ret = slice_del(z);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    {
                                        ret = r_stem_suffix_chain_before_ki(z);
                                        if (ret == 0) {
                                            z.c = (z.l - v_15);
                                            break 'lab20;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                }
                            }
                            break 'l8;
                        }
                        z.c = (z.l - v_14);
                        'lab21: {
                            {
                                ret = r_mark_lAr(z);
                                if (ret == 0) {
                                    break 'lab21;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            z.bra = z.c;
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            {
                                v_16 = (z.l - z.c);
                                'lab22: {
                                    {
                                        ret = r_stem_suffix_chain_before_ki(z);
                                        if (ret == 0) {
                                            z.c = (z.l - v_16);
                                            break 'lab22;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                }
                            }
                            break 'l8;
                        }
                        z.c = (z.l - v_14);
                        {
                            ret = r_stem_suffix_chain_before_ki(z);
                            if (ret == 0) {
                                z.c = (z.l - v_13);
                                break 'lab18;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l8;
                    }
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        z.ket = z.c;
        'lab23: {
            'l9: loop {
                v_17 = (z.l - z.c);
                'lab24: {
                    {
                        ret = r_mark_nUn(z);
                        if (ret == 0) {
                            break 'lab24;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l9;
                }
                z.c = (z.l - v_17);
                {
                    ret = r_mark_ylA(z);
                    if (ret == 0) {
                        break 'lab23;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l9;
            }
            z.bra = z.c;
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
            {
                v_18 = (z.l - z.c);
                'lab25: {
                    'l10: loop {
                        v_19 = (z.l - z.c);
                        z.ket = z.c;
                        'lab26: {
                            {
                                ret = r_mark_lAr(z);
                                if (ret == 0) {
                                    break 'lab26;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            z.bra = z.c;
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            {
                                ret = r_stem_suffix_chain_before_ki(z);
                                if (ret == 0) {
                                    break 'lab26;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l10;
                        }
                        z.c = (z.l - v_19);
                        z.ket = z.c;
                        'lab27: {
                            'l11: loop {
                                v_20 = (z.l - z.c);
                                'lab28: {
                                    {
                                        ret = r_mark_possessives(z);
                                        if (ret == 0) {
                                            break 'lab28;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l11;
                                }
                                z.c = (z.l - v_20);
                                {
                                    ret = r_mark_sU(z);
                                    if (ret == 0) {
                                        break 'lab27;
                                    }
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                break 'l11;
                            }
                            z.bra = z.c;
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            {
                                v_21 = (z.l - z.c);
                                z.ket = z.c;
                                'lab29: {
                                    {
                                        ret = r_mark_lAr(z);
                                        if (ret == 0) {
                                            z.c = (z.l - v_21);
                                            break 'lab29;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    z.bra = z.c;
                                    {
                                        ret = slice_del(z);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    {
                                        ret = r_stem_suffix_chain_before_ki(z);
                                        if (ret == 0) {
                                            z.c = (z.l - v_21);
                                            break 'lab29;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                }
                            }
                            break 'l10;
                        }
                        z.c = (z.l - v_19);
                        {
                            ret = r_stem_suffix_chain_before_ki(z);
                            if (ret == 0) {
                                z.c = (z.l - v_18);
                                break 'lab25;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l10;
                    }
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        z.ket = z.c;
        'lab30: {
            {
                ret = r_mark_lArI(z);
                if (ret == 0) {
                    break 'lab30;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            z.bra = z.c;
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        'lab31: {
            {
                ret = r_stem_suffix_chain_before_ki(z);
                if (ret == 0) {
                    break 'lab31;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        z.ket = z.c;
        'lab32: {
            'l12: loop {
                v_22 = (z.l - z.c);
                'lab33: {
                    {
                        ret = r_mark_DA(z);
                        if (ret == 0) {
                            break 'lab33;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l12;
                }
                z.c = (z.l - v_22);
                'lab34: {
                    {
                        ret = r_mark_yU(z);
                        if (ret == 0) {
                            break 'lab34;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l12;
                }
                z.c = (z.l - v_22);
                {
                    ret = r_mark_yA(z);
                    if (ret == 0) {
                        break 'lab32;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l12;
            }
            z.bra = z.c;
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
            {
                v_23 = (z.l - z.c);
                z.ket = z.c;
                'lab35: {
                    'l13: loop {
                        v_24 = (z.l - z.c);
                        'lab36: {
                            {
                                ret = r_mark_possessives(z);
                                if (ret == 0) {
                                    break 'lab36;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            z.bra = z.c;
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            {
                                v_25 = (z.l - z.c);
                                z.ket = z.c;
                                'lab37: {
                                    {
                                        ret = r_mark_lAr(z);
                                        if (ret == 0) {
                                            z.c = (z.l - v_25);
                                            break 'lab37;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                }
                            }
                            break 'l13;
                        }
                        z.c = (z.l - v_24);
                        {
                            ret = r_mark_lAr(z);
                            if (ret == 0) {
                                z.c = (z.l - v_23);
                                break 'lab35;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l13;
                    }
                    z.bra = z.c;
                    {
                        ret = slice_del(z);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    z.ket = z.c;
                    {
                        ret = r_stem_suffix_chain_before_ki(z);
                        if (ret == 0) {
                            z.c = (z.l - v_23);
                            break 'lab35;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        z.ket = z.c;
        'l14: loop {
            v_26 = (z.l - z.c);
            'lab38: {
                {
                    ret = r_mark_possessives(z);
                    if (ret == 0) {
                        break 'lab38;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l14;
            }
            z.c = (z.l - v_26);
            {
                ret = r_mark_sU(z);
                if (ret <= 0) {
                    return ret;
                }
            }
            break 'l14;
        }
        z.bra = z.c;
        {
            ret = slice_del(z);
            if (ret < 0) {
                return ret;
            }
        }
        {
            v_27 = (z.l - z.c);
            z.ket = z.c;
            'lab39: {
                {
                    ret = r_mark_lAr(z);
                    if (ret == 0) {
                        z.c = (z.l - v_27);
                        break 'lab39;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                z.bra = z.c;
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                {
                    ret = r_stem_suffix_chain_before_ki(z);
                    if (ret == 0) {
                        z.c = (z.l - v_27);
                        break 'lab39;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
            }
        }
        break 'l1;
    }
    return 1;
}

fn r_post_process_last_consonants(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    among_var = find_among_b(z, &A_23, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                {
                    ret = slice_from_s(z, 1, &S_5);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 2, &S_6);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 1, &S_7);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 1, &S_8);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            _ => {}
        }
    }
    return 1;
}

fn r_append_U_to_stems_ending_with_d_or_g(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    z.ket = z.c;
    z.bra = z.c;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 100)) {
                break 'lab0;
            }
            z.c -= 1;
            break 'l1;
        }
        z.c = (z.l - v_1);
        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 103)) {
            return 0;
        }
        z.c -= 1;
        break 'l1;
    }
    if (out_grouping_b_u(z, &G_VOWEL, 97, 305, 1) < 0) {
        return 0;
    }
    'l2: loop {
        v_2 = (z.l - z.c);
        'lab1: {
            'l3: loop {
                v_3 = (z.l - z.c);
                'lab2: {
                    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 97)) {
                        break 'lab2;
                    }
                    z.c -= 1;
                    break 'l3;
                }
                z.c = (z.l - v_3);
                if !(eq_s_b(z, 2, &S_9) != 0) {
                    break 'lab1;
                }
                break 'l3;
            }
            {
                ret = slice_from_s(z, 2, &S_10);
                if (ret < 0) {
                    return ret;
                }
            }
            break 'l2;
        }
        z.c = (z.l - v_2);
        'lab3: {
            'l4: loop {
                v_4 = (z.l - z.c);
                'lab4: {
                    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 101)) {
                        break 'lab4;
                    }
                    z.c -= 1;
                    break 'l4;
                }
                z.c = (z.l - v_4);
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 105)) {
                    break 'lab3;
                }
                z.c -= 1;
                break 'l4;
            }
            {
                ret = slice_from_s(z, 1, &S_11);
                if (ret < 0) {
                    return ret;
                }
            }
            break 'l2;
        }
        z.c = (z.l - v_2);
        'lab5: {
            'l5: loop {
                v_5 = (z.l - z.c);
                'lab6: {
                    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 111)) {
                        break 'lab6;
                    }
                    z.c -= 1;
                    break 'l5;
                }
                z.c = (z.l - v_5);
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 117)) {
                    break 'lab5;
                }
                z.c -= 1;
                break 'l5;
            }
            {
                ret = slice_from_s(z, 1, &S_12);
                if (ret < 0) {
                    return ret;
                }
            }
            break 'l2;
        }
        z.c = (z.l - v_2);
        'l6: loop {
            v_6 = (z.l - z.c);
            'lab7: {
                if !(eq_s_b(z, 2, &S_13) != 0) {
                    break 'lab7;
                }
                break 'l6;
            }
            z.c = (z.l - v_6);
            if !(eq_s_b(z, 2, &S_14) != 0) {
                return 0;
            }
            break 'l6;
        }
        {
            ret = slice_from_s(z, 2, &S_15);
            if (ret < 0) {
                return ret;
            }
        }
        break 'l2;
    }
    return 1;
}

fn r_is_reserved_word(z: &mut Z) -> i32 {
    let mut v_1: i32 = 0;
    if !(eq_s_b(z, 2, &S_16) != 0) {
        return 0;
    }
    {
        v_1 = (z.l - z.c);
        'lab0: {
            if !(eq_s_b(z, 3, &S_17) != 0) {
                z.c = (z.l - v_1);
                break 'lab0;
            }
        }
    }
    if (z.c > z.lb) {
        return 0;
    }
    return 1;
}

fn r_remove_proper_noun_suffix(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    {
        v_1 = z.c;
        z.bra = z.c;
        'lab0: {
            'l1: loop {
                v_2 = z.c;
                'lab1: {
                    {
                        v_3 = z.c;
                        'lab2: {
                            if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 39)) {
                                break 'lab2;
                            }
                            z.c += 1;
                            break 'lab1;
                        }
                        z.c = v_3;
                    }
                    z.c = v_2;
                    break 'l1;
                }
                z.c = v_2;
                {
                    ret = skip_utf8(&z.p, z.c, z.l, 1);
                    if (ret < 0) {
                        break 'lab0;
                    }
                    z.c = ret;
                }
            }
            z.ket = z.c;
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
        }
        z.c = v_1;
    }
    {
        v_4 = z.c;
        'lab3: {
            {
                ret = skip_utf8(&z.p, z.c, z.l, 2);
                if (ret < 0) {
                    break 'lab3;
                }
                z.c = ret;
            }
            'l2: loop {
                v_5 = z.c;
                'lab4: {
                    if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 39)) {
                        break 'lab4;
                    }
                    z.c += 1;
                    z.c = v_5;
                    break 'l2;
                }
                z.c = v_5;
                {
                    ret = skip_utf8(&z.p, z.c, z.l, 1);
                    if (ret < 0) {
                        break 'lab3;
                    }
                    z.c = ret;
                }
            }
            z.bra = z.c;
            z.c = z.l;
            z.ket = z.c;
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
        }
        z.c = v_4;
    }
    return 1;
}

fn r_more_than_one_syllable_word(z: &mut Z) -> i32 {
    let mut i: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        v_1 = z.c;
        {
            i = 2;
            'l1: while (i > 0) {
                {
                    ret = out_grouping_u(z, &G_VOWEL, 97, 305, 1);
                    if (ret < 0) {
                        return 0;
                    }
                    z.c += ret;
                }
                i -= 1;
            }
        }
        z.c = v_1;
    }
    return 1;
}

fn r_postlude(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    z.lb = z.c;
    z.c = z.l;
    {
        v_1 = (z.l - z.c);
        'lab0: {
            {
                ret = r_is_reserved_word(z);
                if (ret == 0) {
                    break 'lab0;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            return 0;
        }
        z.c = (z.l - v_1);
    }
    {
        v_2 = (z.l - z.c);
        {
            ret = r_append_U_to_stems_ending_with_d_or_g(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_2);
    }
    {
        v_3 = (z.l - z.c);
        {
            ret = r_post_process_last_consonants(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_3);
    }
    z.c = z.lb;
    return 1;
}

pub fn stem(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        ret = r_remove_proper_noun_suffix(z);
        if (ret < 0) {
            return ret;
        }
    }
    {
        ret = r_more_than_one_syllable_word(z);
        if (ret <= 0) {
            return ret;
        }
    }
    z.lb = z.c;
    z.c = z.l;
    {
        v_1 = (z.l - z.c);
        {
            ret = r_stem_nominal_verb_suffixes(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_1);
    }
    if !(z.x.b_continue_stemming_noun_suffixes != 0) {
        return 0;
    }
    {
        v_2 = (z.l - z.c);
        {
            ret = r_stem_noun_suffixes(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_2);
    }
    z.c = z.lb;
    return r_postlude(z);
}
