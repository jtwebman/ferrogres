//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_armenian.c`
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
    pub i_p2: i32,
    pub i_pV: i32,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0_0: [u8; 6] = [213, 162, 213, 161, 214, 128];
static S_0_1: [u8; 8] = [214, 128, 213, 184, 214, 128, 213, 164];
static S_0_2: [u8; 10] = [213, 165, 214, 128, 213, 184, 214, 128, 213, 164];
static S_0_3: [u8; 6] = [213, 161, 213, 172, 213, 171];
static S_0_4: [u8; 6] = [213, 161, 213, 175, 213, 171];
static S_0_5: [u8; 8] = [213, 184, 214, 128, 213, 161, 213, 175];
static S_0_6: [u8; 4] = [213, 165, 213, 178];
static S_0_7: [u8; 8] = [213, 190, 213, 184, 214, 130, 213, 182];
static S_0_8: [u8; 8] = [213, 161, 214, 128, 213, 161, 213, 182];
static S_0_9: [u8; 8] = [213, 161, 213, 175, 213, 161, 213, 182];
static S_0_10: [u8; 4] = [213, 165, 213, 182];
static S_0_11: [u8; 8] = [213, 165, 214, 128, 213, 165, 213, 182];
static S_0_12: [u8; 8] = [213, 165, 213, 175, 213, 165, 213, 182];
static S_0_13: [u8; 8] = [213, 184, 214, 128, 213, 167, 213, 182];
static S_0_14: [u8; 4] = [213, 171, 213, 182];
static S_0_15: [u8; 6] = [213, 163, 213, 171, 213, 182];
static S_0_16: [u8; 8] = [213, 184, 213, 190, 213, 171, 213, 182];
static S_0_17: [u8; 8] = [213, 172, 213, 161, 213, 181, 213, 182];
static S_0_18: [u8; 6] = [213, 186, 213, 165, 213, 189];
static S_0_19: [u8; 4] = [213, 171, 213, 190];
static S_0_20: [u8; 4] = [213, 161, 213, 191];
static S_0_21: [u8; 8] = [213, 161, 213, 190, 213, 165, 213, 191];
static S_0_22: [u8; 6] = [213, 175, 213, 184, 213, 191];
static S_1_0: [u8; 4] = [213, 161, 214, 128];
static S_1_1: [u8; 8] = [213, 161, 214, 129, 213, 161, 214, 128];
static S_1_2: [u8; 8] = [213, 165, 214, 129, 213, 161, 214, 128];
static S_1_3: [u8; 10] = [213, 161, 214, 129, 214, 128, 213, 171, 214, 128];
static S_1_4: [u8; 8] = [213, 161, 214, 129, 213, 171, 214, 128];
static S_1_5: [u8; 8] = [213, 165, 214, 129, 213, 171, 214, 128];
static S_1_6: [u8; 10] = [213, 190, 213, 165, 214, 129, 213, 171, 214, 128];
static S_1_7: [u8; 10] = [213, 161, 213, 172, 213, 184, 214, 130, 214, 129];
static S_1_8: [u8; 10] = [213, 165, 213, 172, 213, 184, 214, 130, 214, 129];
static S_1_9: [u8; 4] = [213, 161, 214, 129];
static S_1_10: [u8; 4] = [213, 165, 214, 129];
static S_1_11: [u8; 10] = [213, 161, 214, 129, 214, 128, 213, 165, 214, 129];
static S_1_12: [u8; 8] = [213, 161, 213, 172, 213, 184, 214, 130];
static S_1_13: [u8; 8] = [213, 165, 213, 172, 213, 184, 214, 130];
static S_1_14: [u8; 4] = [213, 161, 214, 132];
static S_1_15: [u8; 6] = [214, 129, 213, 161, 214, 132];
static S_1_16: [u8; 8] = [213, 161, 214, 129, 213, 161, 214, 132];
static S_1_17: [u8; 10] = [213, 161, 214, 129, 214, 128, 213, 171, 214, 132];
static S_1_18: [u8; 8] = [213, 161, 214, 129, 213, 171, 214, 132];
static S_1_19: [u8; 8] = [213, 165, 214, 129, 213, 171, 214, 132];
static S_1_20: [u8; 10] = [213, 190, 213, 165, 214, 129, 213, 171, 214, 132];
static S_1_21: [u8; 6] = [213, 161, 213, 182, 214, 132];
static S_1_22: [u8; 8] = [214, 129, 213, 161, 213, 182, 214, 132];
static S_1_23: [u8; 10] = [213, 161, 214, 129, 213, 161, 213, 182, 214, 132];
static S_1_24: [u8; 12] = [213, 161, 214, 129, 214, 128, 213, 171, 213, 182, 214, 132];
static S_1_25: [u8; 10] = [213, 161, 214, 129, 213, 171, 213, 182, 214, 132];
static S_1_26: [u8; 10] = [213, 165, 214, 129, 213, 171, 213, 182, 214, 132];
static S_1_27: [u8; 12] = [213, 190, 213, 165, 214, 129, 213, 171, 213, 182, 214, 132];
static S_1_28: [u8; 2] = [213, 161];
static S_1_29: [u8; 6] = [213, 161, 214, 129, 213, 161];
static S_1_30: [u8; 6] = [213, 165, 214, 129, 213, 161];
static S_1_31: [u8; 4] = [213, 190, 213, 165];
static S_1_32: [u8; 8] = [213, 161, 214, 129, 214, 128, 213, 171];
static S_1_33: [u8; 6] = [213, 161, 214, 129, 213, 171];
static S_1_34: [u8; 6] = [213, 165, 214, 129, 213, 171];
static S_1_35: [u8; 8] = [213, 190, 213, 165, 214, 129, 213, 171];
static S_1_36: [u8; 4] = [213, 161, 213, 172];
static S_1_37: [u8; 6] = [213, 168, 213, 161, 213, 172];
static S_1_38: [u8; 10] = [213, 161, 214, 129, 213, 182, 213, 161, 213, 172];
static S_1_39: [u8; 8] = [213, 161, 213, 182, 213, 161, 213, 172];
static S_1_40: [u8; 8] = [213, 165, 213, 182, 213, 161, 213, 172];
static S_1_41: [u8; 4] = [213, 165, 213, 172];
static S_1_42: [u8; 6] = [213, 168, 213, 165, 213, 172];
static S_1_43: [u8; 6] = [213, 182, 213, 165, 213, 172];
static S_1_44: [u8; 8] = [214, 129, 213, 182, 213, 165, 213, 172];
static S_1_45: [u8; 10] = [213, 165, 214, 129, 213, 182, 213, 165, 213, 172];
static S_1_46: [u8; 6] = [213, 185, 213, 165, 213, 172];
static S_1_47: [u8; 6] = [213, 190, 213, 165, 213, 172];
static S_1_48: [u8; 10] = [213, 161, 214, 129, 213, 190, 213, 165, 213, 172];
static S_1_49: [u8; 10] = [213, 165, 214, 129, 213, 190, 213, 165, 213, 172];
static S_1_50: [u8; 6] = [213, 191, 213, 165, 213, 172];
static S_1_51: [u8; 8] = [213, 161, 213, 191, 213, 165, 213, 172];
static S_1_52: [u8; 8] = [213, 184, 213, 191, 213, 165, 213, 172];
static S_1_53: [u8; 10] = [213, 175, 213, 184, 213, 191, 213, 165, 213, 172];
static S_1_54: [u8; 6] = [213, 190, 213, 161, 213, 174];
static S_1_55: [u8; 6] = [213, 184, 214, 130, 213, 180];
static S_1_56: [u8; 8] = [213, 190, 213, 184, 214, 130, 213, 180];
static S_1_57: [u8; 4] = [213, 161, 213, 182];
static S_1_58: [u8; 6] = [214, 129, 213, 161, 213, 182];
static S_1_59: [u8; 8] = [213, 161, 214, 129, 213, 161, 213, 182];
static S_1_60: [u8; 10] = [213, 161, 214, 129, 214, 128, 213, 171, 213, 182];
static S_1_61: [u8; 8] = [213, 161, 214, 129, 213, 171, 213, 182];
static S_1_62: [u8; 8] = [213, 165, 214, 129, 213, 171, 213, 182];
static S_1_63: [u8; 10] = [213, 190, 213, 165, 214, 129, 213, 171, 213, 182];
static S_1_64: [u8; 8] = [213, 161, 213, 172, 213, 171, 213, 189];
static S_1_65: [u8; 8] = [213, 165, 213, 172, 213, 171, 213, 189];
static S_1_66: [u8; 4] = [213, 161, 213, 190];
static S_1_67: [u8; 8] = [213, 161, 214, 129, 213, 161, 213, 190];
static S_1_68: [u8; 8] = [213, 165, 214, 129, 213, 161, 213, 190];
static S_1_69: [u8; 8] = [213, 161, 213, 172, 213, 184, 213, 190];
static S_1_70: [u8; 8] = [213, 165, 213, 172, 213, 184, 213, 190];
static S_2_0: [u8; 6] = [213, 163, 213, 161, 214, 128];
static S_2_1: [u8; 6] = [213, 190, 213, 184, 214, 128];
static S_2_2: [u8; 8] = [213, 161, 213, 190, 213, 184, 214, 128];
static S_2_3: [u8; 8] = [213, 161, 213, 182, 214, 133, 214, 129];
static S_2_4: [u8; 4] = [213, 184, 214, 129];
static S_2_5: [u8; 4] = [213, 184, 214, 130];
static S_2_6: [u8; 2] = [214, 132];
static S_2_7: [u8; 6] = [213, 161, 214, 128, 214, 132];
static S_2_8: [u8; 6] = [213, 185, 213, 165, 214, 132];
static S_2_9: [u8; 4] = [213, 171, 214, 132];
static S_2_10: [u8; 8] = [213, 161, 213, 172, 213, 171, 214, 132];
static S_2_11: [u8; 8] = [213, 161, 213, 182, 213, 171, 214, 132];
static S_2_12: [u8; 8] = [213, 190, 213, 161, 213, 174, 214, 132];
static S_2_13: [u8; 8] = [213, 184, 214, 130, 213, 181, 214, 132];
static S_2_14: [u8; 8] = [213, 184, 214, 130, 213, 182, 214, 132];
static S_2_15: [u8; 10] = [213, 180, 213, 184, 214, 130, 213, 182, 214, 132];
static S_2_16: [u8; 6] = [213, 165, 213, 182, 214, 132];
static S_2_17: [u8; 6] = [213, 184, 213, 182, 214, 132];
static S_2_18: [u8; 6] = [213, 171, 213, 185, 214, 132];
static S_2_19: [u8; 6] = [213, 184, 214, 128, 213, 164];
static S_2_20: [u8; 8] = [213, 184, 214, 130, 213, 181, 213, 169];
static S_2_21: [u8; 4] = [214, 129, 213, 171];
static S_2_22: [u8; 8] = [213, 184, 214, 130, 213, 176, 213, 171];
static S_2_23: [u8; 4] = [213, 171, 213, 172];
static S_2_24: [u8; 6] = [213, 184, 214, 130, 213, 175];
static S_2_25: [u8; 4] = [213, 161, 213, 175];
static S_2_26: [u8; 6] = [213, 181, 213, 161, 213, 175];
static S_2_27: [u8; 8] = [213, 161, 213, 182, 213, 161, 213, 175];
static S_2_28: [u8; 4] = [213, 171, 213, 175];
static S_2_29: [u8; 8] = [213, 181, 213, 184, 214, 130, 213, 182];
static S_2_30: [u8; 14] = [
    213, 184, 214, 130, 213, 169, 213, 181, 213, 184, 214, 130, 213, 182,
];
static S_2_31: [u8; 4] = [213, 161, 213, 182];
static S_2_32: [u8; 8] = [213, 161, 214, 128, 213, 161, 213, 182];
static S_2_33: [u8; 6] = [213, 186, 213, 161, 213, 182];
static S_2_34: [u8; 8] = [213, 189, 213, 191, 213, 161, 213, 182];
static S_2_35: [u8; 8] = [213, 165, 213, 178, 213, 167, 213, 182];
static S_2_36: [u8; 6] = [213, 161, 213, 174, 213, 184];
static S_2_37: [u8; 4] = [213, 171, 213, 185];
static S_2_38: [u8; 6] = [213, 184, 214, 130, 213, 189];
static S_2_39: [u8; 8] = [213, 184, 214, 130, 213, 189, 213, 191];
static S_3_0: [u8; 4] = [213, 165, 214, 128];
static S_3_1: [u8; 6] = [213, 182, 213, 165, 214, 128];
static S_3_2: [u8; 2] = [214, 129];
static S_3_3: [u8; 6] = [213, 184, 214, 130, 214, 129];
static S_3_4: [u8; 4] = [213, 171, 214, 129];
static S_3_5: [u8; 8] = [213, 165, 214, 128, 213, 171, 214, 129];
static S_3_6: [u8; 10] = [213, 182, 213, 165, 214, 128, 213, 171, 214, 129];
static S_3_7: [u8; 6] = [214, 129, 213, 171, 214, 129];
static S_3_8: [u8; 10] = [213, 190, 213, 161, 213, 182, 213, 171, 214, 129];
static S_3_9: [u8; 8] = [213, 184, 213, 187, 213, 171, 214, 129];
static S_3_10: [u8; 6] = [213, 190, 213, 171, 214, 129];
static S_3_11: [u8; 4] = [213, 184, 214, 129];
static S_3_12: [u8; 4] = [213, 189, 213, 161];
static S_3_13: [u8; 4] = [213, 190, 213, 161];
static S_3_14: [u8; 6] = [213, 161, 213, 180, 213, 162];
static S_3_15: [u8; 2] = [213, 164];
static S_3_16: [u8; 6] = [213, 165, 214, 128, 213, 164];
static S_3_17: [u8; 8] = [213, 182, 213, 165, 214, 128, 213, 164];
static S_3_18: [u8; 6] = [213, 184, 214, 130, 213, 164];
static S_3_19: [u8; 6] = [213, 161, 213, 182, 213, 164];
static S_3_20: [u8; 14] = [
    213, 184, 214, 130, 213, 169, 213, 181, 213, 161, 213, 182, 213, 164,
];
static S_3_21: [u8; 8] = [213, 190, 213, 161, 213, 182, 213, 164];
static S_3_22: [u8; 6] = [213, 184, 213, 187, 213, 164];
static S_3_23: [u8; 2] = [213, 168];
static S_3_24: [u8; 6] = [213, 165, 214, 128, 213, 168];
static S_3_25: [u8; 8] = [213, 182, 213, 165, 214, 128, 213, 168];
static S_3_26: [u8; 6] = [213, 161, 213, 182, 213, 168];
static S_3_27: [u8; 14] = [
    213, 184, 214, 130, 213, 169, 213, 181, 213, 161, 213, 182, 213, 168,
];
static S_3_28: [u8; 8] = [213, 190, 213, 161, 213, 182, 213, 168];
static S_3_29: [u8; 6] = [213, 184, 213, 187, 213, 168];
static S_3_30: [u8; 2] = [213, 171];
static S_3_31: [u8; 6] = [213, 165, 214, 128, 213, 171];
static S_3_32: [u8; 8] = [213, 182, 213, 165, 214, 128, 213, 171];
static S_3_33: [u8; 4] = [213, 190, 213, 171];
static S_3_34: [u8; 10] = [213, 165, 214, 128, 213, 184, 214, 130, 213, 180];
static S_3_35: [u8; 12] = [213, 182, 213, 165, 214, 128, 213, 184, 214, 130, 213, 180];
static S_3_36: [u8; 10] = [213, 161, 213, 182, 213, 184, 214, 130, 213, 180];
static S_3_37: [u8; 2] = [213, 182];
static S_3_38: [u8; 6] = [213, 165, 214, 128, 213, 182];
static S_3_39: [u8; 8] = [213, 182, 213, 165, 214, 128, 213, 182];
static S_3_40: [u8; 6] = [213, 184, 214, 130, 213, 182];
static S_3_41: [u8; 4] = [213, 161, 213, 182];
static S_3_42: [u8; 12] = [213, 184, 214, 130, 213, 169, 213, 181, 213, 161, 213, 182];
static S_3_43: [u8; 6] = [213, 190, 213, 161, 213, 182];
static S_3_44: [u8; 4] = [213, 171, 213, 182];
static S_3_45: [u8; 8] = [213, 165, 214, 128, 213, 171, 213, 182];
static S_3_46: [u8; 10] = [213, 182, 213, 165, 214, 128, 213, 171, 213, 182];
static S_3_47: [u8; 14] = [
    213, 184, 214, 130, 213, 169, 213, 181, 213, 161, 213, 182, 213, 182,
];
static S_3_48: [u8; 4] = [213, 184, 213, 187];
static S_3_49: [u8; 14] = [
    213, 184, 214, 130, 213, 169, 213, 181, 213, 161, 213, 182, 213, 189,
];
static S_3_50: [u8; 8] = [213, 190, 213, 161, 213, 182, 213, 189];
static S_3_51: [u8; 6] = [213, 184, 213, 187, 213, 189];
static S_3_52: [u8; 4] = [213, 184, 213, 190];
static S_3_53: [u8; 8] = [213, 165, 214, 128, 213, 184, 213, 190];
static S_3_54: [u8; 10] = [213, 182, 213, 165, 214, 128, 213, 184, 213, 190];
static S_3_55: [u8; 8] = [213, 161, 213, 182, 213, 184, 213, 190];
static S_3_56: [u8; 6] = [213, 190, 213, 184, 213, 190];
static G_V: [u8; 5] = [209, 4, 128, 0, 18];
static A_0: [Among; 23] = [
    Among {
        s: &S_0_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_2,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_4,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_7,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_8,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_10,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_11,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_12,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_13,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_14,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_15,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_16,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_17,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_18,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_19,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_20,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_21,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_22,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_1: [Among; 71] = [
    Among {
        s: &S_1_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_1,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_2,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_4,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_6,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_7,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_8,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_10,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_11,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_12,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_13,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_14,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_15,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_16,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_17,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_18,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_19,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_20,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_21,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_22,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_23,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_24,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_25,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_26,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_27,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_28,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_29,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_30,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_31,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_32,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_33,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_34,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_35,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_36,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_37,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_38,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_39,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_40,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_41,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_42,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_43,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_44,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_45,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_46,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_47,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_48,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_49,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_50,
        substring_i: -9,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_51,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_52,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_53,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_54,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_55,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_56,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_57,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_58,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_59,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_60,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_61,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_62,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_63,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_64,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_65,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_66,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_67,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_68,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_69,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_70,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_2: [Among; 40] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_2,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_4,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_7,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_8,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_9,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_10,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_11,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_12,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_13,
        substring_i: -7,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_14,
        substring_i: -8,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_15,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_16,
        substring_i: -10,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_17,
        substring_i: -11,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_18,
        substring_i: -12,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_19,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_20,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_21,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_22,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_23,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_24,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_25,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_26,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_27,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_28,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_29,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_30,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_31,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_32,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_33,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_34,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_35,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_36,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_37,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_38,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_39,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_3: [Among; 57] = [
    Among {
        s: &S_3_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_1,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_3,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_4,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_5,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_6,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_7,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_8,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_9,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_10,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_11,
        substring_i: -9,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_12,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_13,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_14,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_15,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_16,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_17,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_18,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_19,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_20,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_21,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_22,
        substring_i: -7,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_23,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_24,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_25,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_26,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_27,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_28,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_29,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_30,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_31,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_32,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_33,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_34,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_35,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_36,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_37,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_38,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_39,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_40,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_41,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_42,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_43,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_44,
        substring_i: -7,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_45,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_46,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_47,
        substring_i: -10,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_48,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_49,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_50,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_51,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_52,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_53,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_54,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_55,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_56,
        substring_i: -4,
        result: 1,
        function: 0,
    },
];

fn r_mark_regions(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.x.i_pV = z.l;
    z.x.i_p2 = z.l;
    {
        v_1 = z.c;
        'lab0: {
            {
                ret = out_grouping_u(z, &G_V, 1377, 1413, 1);
                if (ret < 0) {
                    break 'lab0;
                }
                z.c += ret;
            }
            z.x.i_pV = z.c;
            {
                ret = in_grouping_u(z, &G_V, 1377, 1413, 1);
                if (ret < 0) {
                    break 'lab0;
                }
                z.c += ret;
            }
            {
                ret = out_grouping_u(z, &G_V, 1377, 1413, 1);
                if (ret < 0) {
                    break 'lab0;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 1377, 1413, 1);
                if (ret < 0) {
                    break 'lab0;
                }
                z.c += ret;
            }
            z.x.i_p2 = z.c;
        }
        z.c = v_1;
    }
    return 1;
}

fn r_R2(z: &mut Z) -> i32 {
    return ((z.x.i_p2 <= z.c) as i32);
}

fn r_adjective(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(find_among_b(z, &A_0, None) != 0) {
        return 0;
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

fn r_verb(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(find_among_b(z, &A_1, None) != 0) {
        return 0;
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

fn r_noun(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(find_among_b(z, &A_2, None) != 0) {
        return 0;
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

fn r_ending(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(find_among_b(z, &A_3, None) != 0) {
        return 0;
    }
    z.bra = z.c;
    {
        ret = r_R2(z);
        if (ret <= 0) {
            return ret;
        }
    }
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
    {
        ret = r_mark_regions(z);
        if (ret < 0) {
            return ret;
        }
    }
    z.lb = z.c;
    z.c = z.l;
    {
        if (z.c < z.x.i_pV) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_pV;
        {
            v_2 = (z.l - z.c);
            {
                ret = r_ending(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_2);
        }
        {
            v_3 = (z.l - z.c);
            {
                ret = r_verb(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_3);
        }
        {
            v_4 = (z.l - z.c);
            {
                ret = r_adjective(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_4);
        }
        {
            v_5 = (z.l - z.c);
            {
                ret = r_noun(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_5);
        }
        z.lb = v_1;
    }
    z.c = z.lb;
    return 1;
}
