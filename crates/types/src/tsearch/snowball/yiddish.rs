//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_yiddish.c`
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
    pub i_p1: i32,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 2] = [214, 188];
static S_1: [u8; 2] = [215, 176];
static S_2: [u8; 2] = [214, 180];
static S_3: [u8; 2] = [215, 177];
static S_4: [u8; 2] = [214, 180];
static S_5: [u8; 2] = [215, 178];
static S_6: [u8; 2] = [215, 155];
static S_7: [u8; 2] = [215, 158];
static S_8: [u8; 2] = [215, 160];
static S_9: [u8; 2] = [215, 164];
static S_10: [u8; 2] = [215, 166];
static S_11: [u8; 4] = [215, 146, 215, 162];
static S_12: [u8; 4] = [215, 156, 215, 152];
static S_13: [u8; 4] = [215, 145, 215, 160];
static S_14: [u8; 2] = [71, 69];
static S_15: [u8; 8] = [215, 166, 215, 149, 215, 146, 215, 160];
static S_16: [u8; 8] = [215, 166, 215, 149, 215, 167, 215, 152];
static S_17: [u8; 8] = [215, 166, 215, 149, 215, 167, 215, 160];
static S_18: [u8; 8] = [215, 146, 215, 162, 215, 145, 215, 160];
static S_19: [u8; 4] = [215, 146, 215, 162];
static S_20: [u8; 2] = [71, 69];
static S_21: [u8; 4] = [215, 166, 215, 149];
static S_22: [u8; 3] = [84, 83, 85];
static S_23: [u8; 4] = [215, 153, 215, 162];
static S_24: [u8; 4] = [215, 146, 215, 178];
static S_25: [u8; 6] = [215, 160, 215, 162, 215, 158];
static S_26: [u8; 6] = [215, 158, 215, 178, 215, 147];
static S_27: [u8; 6] = [215, 145, 215, 178, 215, 152];
static S_28: [u8; 6] = [215, 145, 215, 178, 215, 161];
static S_29: [u8; 6] = [215, 176, 215, 178, 215, 150];
static S_30: [u8; 8] = [215, 152, 215, 168, 215, 178, 215, 145];
static S_31: [u8; 6] = [215, 156, 215, 178, 215, 152];
static S_32: [u8; 8] = [215, 167, 215, 156, 215, 178, 215, 145];
static S_33: [u8; 6] = [215, 168, 215, 178, 215, 145];
static S_34: [u8; 6] = [215, 168, 215, 178, 215, 161];
static S_35: [u8; 8] = [215, 169, 215, 176, 215, 178, 215, 146];
static S_36: [u8; 8] = [215, 169, 215, 158, 215, 178, 215, 161];
static S_37: [u8; 8] = [215, 169, 215, 160, 215, 178, 215, 147];
static S_38: [u8; 8] = [215, 169, 215, 168, 215, 178, 215, 145];
static S_39: [u8; 8] = [215, 145, 215, 153, 215, 160, 215, 147];
static S_40: [u8; 8] = [215, 176, 215, 153, 215, 152, 215, 169];
static S_41: [u8; 8] = [215, 150, 215, 153, 215, 160, 215, 146];
static S_42: [u8; 10] = [215, 152, 215, 168, 215, 153, 215, 160, 215, 167];
static S_43: [u8; 10] = [215, 166, 215, 176, 215, 153, 215, 160, 215, 146];
static S_44: [u8; 10] = [215, 169, 215, 156, 215, 153, 215, 160, 215, 146];
static S_45: [u8; 6] = [215, 145, 215, 178, 215, 146];
static S_46: [u8; 6] = [215, 148, 215, 178, 215, 145];
static S_47: [u8; 12] = [215, 164, 215, 144, 215, 168, 215, 156, 215, 153, 215, 168];
static S_48: [u8; 6] = [215, 169, 215, 152, 215, 178];
static S_49: [u8; 8] = [215, 169, 215, 176, 215, 162, 215, 168];
static S_50: [u8; 2] = [215, 152];
static S_51: [u8; 8] = [215, 145, 215, 168, 215, 144, 215, 155];
static S_52: [u8; 4] = [215, 146, 215, 162];
static S_53: [u8; 10] = [215, 145, 215, 168, 215, 162, 215, 160, 215, 146];
static S_54: [u8; 4] = [215, 146, 215, 178];
static S_55: [u8; 6] = [215, 160, 215, 162, 215, 158];
static S_56: [u8; 8] = [215, 169, 215, 168, 215, 178, 215, 145];
static S_57: [u8; 6] = [215, 158, 215, 178, 215, 147];
static S_58: [u8; 6] = [215, 145, 215, 178, 215, 152];
static S_59: [u8; 6] = [215, 145, 215, 178, 215, 161];
static S_60: [u8; 6] = [215, 176, 215, 178, 215, 150];
static S_61: [u8; 8] = [215, 152, 215, 168, 215, 178, 215, 145];
static S_62: [u8; 6] = [215, 156, 215, 178, 215, 152];
static S_63: [u8; 8] = [215, 167, 215, 156, 215, 178, 215, 145];
static S_64: [u8; 6] = [215, 168, 215, 178, 215, 145];
static S_65: [u8; 6] = [215, 168, 215, 178, 215, 161];
static S_66: [u8; 8] = [215, 169, 215, 176, 215, 178, 215, 146];
static S_67: [u8; 8] = [215, 169, 215, 158, 215, 178, 215, 161];
static S_68: [u8; 8] = [215, 169, 215, 160, 215, 178, 215, 147];
static S_69: [u8; 8] = [215, 145, 215, 153, 215, 160, 215, 147];
static S_70: [u8; 8] = [215, 176, 215, 153, 215, 152, 215, 169];
static S_71: [u8; 8] = [215, 150, 215, 153, 215, 160, 215, 146];
static S_72: [u8; 10] = [215, 152, 215, 168, 215, 153, 215, 160, 215, 167];
static S_73: [u8; 10] = [215, 166, 215, 176, 215, 153, 215, 160, 215, 146];
static S_74: [u8; 10] = [215, 169, 215, 156, 215, 153, 215, 160, 215, 146];
static S_75: [u8; 6] = [215, 145, 215, 178, 215, 146];
static S_76: [u8; 6] = [215, 148, 215, 178, 215, 145];
static S_77: [u8; 12] = [215, 164, 215, 144, 215, 168, 215, 156, 215, 153, 215, 168];
static S_78: [u8; 6] = [215, 169, 215, 152, 215, 178];
static S_79: [u8; 8] = [215, 169, 215, 176, 215, 162, 215, 168];
static S_80: [u8; 10] = [215, 145, 215, 168, 215, 162, 215, 160, 215, 146];
static S_81: [u8; 2] = [215, 148];
static S_82: [u8; 2] = [215, 146];
static S_83: [u8; 2] = [215, 169];
static S_84: [u8; 4] = [215, 153, 215, 161];
static S_85: [u8; 2] = [71, 69];
static S_86: [u8; 3] = [84, 83, 85];
static S_0_0: [u8; 4] = [215, 149, 215, 149];
static S_0_1: [u8; 4] = [215, 149, 215, 153];
static S_0_2: [u8; 4] = [215, 153, 215, 153];
static S_0_3: [u8; 2] = [215, 154];
static S_0_4: [u8; 2] = [215, 157];
static S_0_5: [u8; 2] = [215, 159];
static S_0_6: [u8; 2] = [215, 163];
static S_0_7: [u8; 2] = [215, 165];
static S_1_0: [u8; 10] = [215, 144, 215, 147, 215, 149, 215, 168, 215, 155];
static S_1_1: [u8; 8] = [215, 144, 215, 148, 215, 153, 215, 160];
static S_1_2: [u8; 8] = [215, 144, 215, 148, 215, 162, 215, 168];
static S_1_3: [u8; 8] = [215, 144, 215, 148, 215, 178, 215, 158];
static S_1_4: [u8; 6] = [215, 144, 215, 149, 215, 158];
static S_1_5: [u8; 12] = [215, 144, 215, 149, 215, 160, 215, 152, 215, 162, 215, 168];
static S_1_6: [u8; 10] = [215, 144, 215, 153, 215, 145, 215, 162, 215, 168];
static S_1_7: [u8; 4] = [215, 144, 215, 160];
static S_1_8: [u8; 6] = [215, 144, 215, 160, 215, 152];
static S_1_9: [u8; 14] = [
    215, 144, 215, 160, 215, 152, 215, 167, 215, 162, 215, 146, 215, 160,
];
static S_1_10: [u8; 12] = [215, 144, 215, 160, 215, 153, 215, 147, 215, 162, 215, 168];
static S_1_11: [u8; 4] = [215, 144, 215, 164];
static S_1_12: [u8; 8] = [215, 144, 215, 164, 215, 153, 215, 168];
static S_1_13: [u8; 10] = [215, 144, 215, 167, 215, 162, 215, 146, 215, 160];
static S_1_14: [u8; 8] = [215, 144, 215, 168, 215, 144, 215, 164];
static S_1_15: [u8; 8] = [215, 144, 215, 168, 215, 149, 215, 158];
static S_1_16: [u8; 14] = [
    215, 144, 215, 168, 215, 149, 215, 160, 215, 152, 215, 162, 215, 168,
];
static S_1_17: [u8; 12] = [215, 144, 215, 168, 215, 153, 215, 145, 215, 162, 215, 168];
static S_1_18: [u8; 8] = [215, 144, 215, 168, 215, 177, 215, 161];
static S_1_19: [u8; 8] = [215, 144, 215, 168, 215, 177, 215, 164];
static S_1_20: [u8; 8] = [215, 144, 215, 168, 215, 178, 215, 160];
static S_1_21: [u8; 8] = [215, 144, 215, 176, 215, 162, 215, 167];
static S_1_22: [u8; 6] = [215, 144, 215, 177, 215, 161];
static S_1_23: [u8; 6] = [215, 144, 215, 177, 215, 164];
static S_1_24: [u8; 6] = [215, 144, 215, 178, 215, 160];
static S_1_25: [u8; 4] = [215, 145, 215, 144];
static S_1_26: [u8; 4] = [215, 145, 215, 178];
static S_1_27: [u8; 8] = [215, 147, 215, 149, 215, 168, 215, 155];
static S_1_28: [u8; 6] = [215, 147, 215, 162, 215, 168];
static S_1_29: [u8; 6] = [215, 158, 215, 153, 215, 152];
static S_1_30: [u8; 6] = [215, 160, 215, 144, 215, 155];
static S_1_31: [u8; 6] = [215, 164, 215, 144, 215, 168];
static S_1_32: [u8; 10] = [215, 164, 215, 144, 215, 168, 215, 145, 215, 178];
static S_1_33: [u8; 10] = [215, 164, 215, 144, 215, 168, 215, 177, 215, 161];
static S_1_34: [u8; 16] = [
    215, 164, 215, 149, 215, 160, 215, 144, 215, 160, 215, 147, 215, 162, 215, 168,
];
static S_1_35: [u8; 4] = [215, 166, 215, 149];
static S_1_36: [u8; 14] = [
    215, 166, 215, 149, 215, 150, 215, 144, 215, 158, 215, 162, 215, 160,
];
static S_1_37: [u8; 10] = [215, 166, 215, 149, 215, 160, 215, 177, 215, 164];
static S_1_38: [u8; 10] = [215, 166, 215, 149, 215, 168, 215, 153, 215, 167];
static S_1_39: [u8; 4] = [215, 166, 215, 162];
static S_2_0: [u8; 6] = [215, 147, 215, 150, 215, 169];
static S_2_1: [u8; 6] = [215, 169, 215, 152, 215, 168];
static S_2_2: [u8; 6] = [215, 169, 215, 152, 215, 169];
static S_2_3: [u8; 6] = [215, 169, 215, 164, 215, 168];
static S_3_0: [u8; 8] = [215, 167, 215, 156, 215, 153, 215, 145];
static S_3_1: [u8; 6] = [215, 168, 215, 153, 215, 145];
static S_3_2: [u8; 8] = [215, 152, 215, 168, 215, 153, 215, 145];
static S_3_3: [u8; 8] = [215, 169, 215, 168, 215, 153, 215, 145];
static S_3_4: [u8; 6] = [215, 148, 215, 177, 215, 145];
static S_3_5: [u8; 8] = [215, 169, 215, 176, 215, 153, 215, 146];
static S_3_6: [u8; 8] = [215, 146, 215, 144, 215, 160, 215, 146];
static S_3_7: [u8; 8] = [215, 150, 215, 149, 215, 160, 215, 146];
static S_3_8: [u8; 10] = [215, 169, 215, 156, 215, 149, 215, 160, 215, 146];
static S_3_9: [u8; 10] = [215, 166, 215, 176, 215, 149, 215, 160, 215, 146];
static S_3_10: [u8; 6] = [215, 145, 215, 177, 215, 146];
static S_3_11: [u8; 8] = [215, 145, 215, 149, 215, 160, 215, 147];
static S_3_12: [u8; 6] = [215, 176, 215, 153, 215, 150];
static S_3_13: [u8; 6] = [215, 145, 215, 153, 215, 152];
static S_3_14: [u8; 6] = [215, 156, 215, 153, 215, 152];
static S_3_15: [u8; 6] = [215, 158, 215, 153, 215, 152];
static S_3_16: [u8; 8] = [215, 169, 215, 160, 215, 153, 215, 152];
static S_3_17: [u8; 6] = [215, 160, 215, 149, 215, 158];
static S_3_18: [u8; 8] = [215, 169, 215, 152, 215, 144, 215, 160];
static S_3_19: [u8; 6] = [215, 145, 215, 153, 215, 161];
static S_3_20: [u8; 8] = [215, 169, 215, 158, 215, 153, 215, 161];
static S_3_21: [u8; 6] = [215, 168, 215, 153, 215, 161];
static S_3_22: [u8; 10] = [215, 152, 215, 168, 215, 149, 215, 160, 215, 167];
static S_3_23: [u8; 12] = [215, 164, 215, 144, 215, 168, 215, 156, 215, 177, 215, 168];
static S_3_24: [u8; 8] = [215, 169, 215, 176, 215, 177, 215, 168];
static S_3_25: [u8; 8] = [215, 176, 215, 149, 215, 152, 215, 169];
static S_4_0: [u8; 6] = [215, 149, 215, 160, 215, 146];
static S_4_1: [u8; 6] = [215, 161, 215, 152, 215, 149];
static S_4_2: [u8; 2] = [215, 152];
static S_4_3: [u8; 10] = [215, 145, 215, 168, 215, 144, 215, 155, 215, 152];
static S_4_4: [u8; 4] = [215, 161, 215, 152];
static S_4_5: [u8; 6] = [215, 153, 215, 161, 215, 152];
static S_4_6: [u8; 4] = [215, 162, 215, 152];
static S_4_7: [u8; 8] = [215, 169, 215, 144, 215, 164, 215, 152];
static S_4_8: [u8; 6] = [215, 148, 215, 178, 215, 152];
static S_4_9: [u8; 6] = [215, 167, 215, 178, 215, 152];
static S_4_10: [u8; 8] = [215, 153, 215, 167, 215, 178, 215, 152];
static S_4_11: [u8; 6] = [215, 156, 215, 162, 215, 155];
static S_4_12: [u8; 8] = [215, 162, 215, 156, 215, 162, 215, 155];
static S_4_13: [u8; 6] = [215, 153, 215, 150, 215, 158];
static S_4_14: [u8; 4] = [215, 153, 215, 158];
static S_4_15: [u8; 4] = [215, 162, 215, 158];
static S_4_16: [u8; 8] = [215, 162, 215, 160, 215, 162, 215, 158];
static S_4_17: [u8; 10] = [215, 152, 215, 162, 215, 160, 215, 162, 215, 158];
static S_4_18: [u8; 2] = [215, 160];
static S_4_19: [u8; 10] = [215, 167, 215, 156, 215, 153, 215, 145, 215, 160];
static S_4_20: [u8; 8] = [215, 168, 215, 153, 215, 145, 215, 160];
static S_4_21: [u8; 10] = [215, 152, 215, 168, 215, 153, 215, 145, 215, 160];
static S_4_22: [u8; 10] = [215, 169, 215, 168, 215, 153, 215, 145, 215, 160];
static S_4_23: [u8; 8] = [215, 148, 215, 177, 215, 145, 215, 160];
static S_4_24: [u8; 10] = [215, 169, 215, 176, 215, 153, 215, 146, 215, 160];
static S_4_25: [u8; 10] = [215, 150, 215, 149, 215, 160, 215, 146, 215, 160];
static S_4_26: [u8; 12] = [215, 169, 215, 156, 215, 149, 215, 160, 215, 146, 215, 160];
static S_4_27: [u8; 12] = [215, 166, 215, 176, 215, 149, 215, 160, 215, 146, 215, 160];
static S_4_28: [u8; 8] = [215, 145, 215, 177, 215, 146, 215, 160];
static S_4_29: [u8; 10] = [215, 145, 215, 149, 215, 160, 215, 147, 215, 160];
static S_4_30: [u8; 8] = [215, 176, 215, 153, 215, 150, 215, 160];
static S_4_31: [u8; 4] = [215, 152, 215, 160];
static S_4_32: [u8; 10] = [71, 69, 215, 145, 215, 153, 215, 152, 215, 160];
static S_4_33: [u8; 10] = [71, 69, 215, 156, 215, 153, 215, 152, 215, 160];
static S_4_34: [u8; 10] = [71, 69, 215, 158, 215, 153, 215, 152, 215, 160];
static S_4_35: [u8; 10] = [215, 169, 215, 160, 215, 153, 215, 152, 215, 160];
static S_4_36: [u8; 6] = [215, 161, 215, 152, 215, 160];
static S_4_37: [u8; 8] = [215, 153, 215, 161, 215, 152, 215, 160];
static S_4_38: [u8; 6] = [215, 162, 215, 152, 215, 160];
static S_4_39: [u8; 10] = [71, 69, 215, 145, 215, 153, 215, 161, 215, 160];
static S_4_40: [u8; 10] = [215, 169, 215, 158, 215, 153, 215, 161, 215, 160];
static S_4_41: [u8; 10] = [71, 69, 215, 168, 215, 153, 215, 161, 215, 160];
static S_4_42: [u8; 4] = [215, 162, 215, 160];
static S_4_43: [u8; 12] = [215, 146, 215, 144, 215, 160, 215, 146, 215, 162, 215, 160];
static S_4_44: [u8; 8] = [215, 162, 215, 156, 215, 162, 215, 160];
static S_4_45: [u8; 10] = [215, 160, 215, 149, 215, 158, 215, 162, 215, 160];
static S_4_46: [u8; 10] = [215, 153, 215, 150, 215, 158, 215, 162, 215, 160];
static S_4_47: [u8; 12] = [215, 169, 215, 152, 215, 144, 215, 160, 215, 162, 215, 160];
static S_4_48: [u8; 12] = [215, 152, 215, 168, 215, 149, 215, 160, 215, 167, 215, 160];
static S_4_49: [u8; 14] = [
    215, 164, 215, 144, 215, 168, 215, 156, 215, 177, 215, 168, 215, 160,
];
static S_4_50: [u8; 10] = [215, 169, 215, 176, 215, 177, 215, 168, 215, 160];
static S_4_51: [u8; 10] = [215, 176, 215, 149, 215, 152, 215, 169, 215, 160];
static S_4_52: [u8; 6] = [215, 146, 215, 178, 215, 160];
static S_4_53: [u8; 2] = [215, 161];
static S_4_54: [u8; 4] = [215, 152, 215, 161];
static S_4_55: [u8; 6] = [215, 162, 215, 152, 215, 161];
static S_4_56: [u8; 4] = [215, 160, 215, 161];
static S_4_57: [u8; 6] = [215, 152, 215, 160, 215, 161];
static S_4_58: [u8; 6] = [215, 162, 215, 160, 215, 161];
static S_4_59: [u8; 4] = [215, 162, 215, 161];
static S_4_60: [u8; 6] = [215, 153, 215, 162, 215, 161];
static S_4_61: [u8; 8] = [215, 162, 215, 156, 215, 162, 215, 161];
static S_4_62: [u8; 6] = [215, 162, 215, 168, 215, 161];
static S_4_63: [u8; 10] = [215, 162, 215, 160, 215, 162, 215, 168, 215, 161];
static S_4_64: [u8; 2] = [215, 162];
static S_4_65: [u8; 4] = [215, 152, 215, 162];
static S_4_66: [u8; 6] = [215, 161, 215, 152, 215, 162];
static S_4_67: [u8; 6] = [215, 162, 215, 152, 215, 162];
static S_4_68: [u8; 4] = [215, 153, 215, 162];
static S_4_69: [u8; 6] = [215, 162, 215, 156, 215, 162];
static S_4_70: [u8; 6] = [215, 162, 215, 160, 215, 162];
static S_4_71: [u8; 8] = [215, 152, 215, 162, 215, 160, 215, 162];
static S_4_72: [u8; 4] = [215, 162, 215, 168];
static S_4_73: [u8; 6] = [215, 152, 215, 162, 215, 168];
static S_4_74: [u8; 8] = [215, 161, 215, 152, 215, 162, 215, 168];
static S_4_75: [u8; 8] = [215, 162, 215, 152, 215, 162, 215, 168];
static S_4_76: [u8; 8] = [215, 162, 215, 160, 215, 162, 215, 168];
static S_4_77: [u8; 10] = [215, 152, 215, 162, 215, 160, 215, 162, 215, 168];
static S_4_78: [u8; 4] = [215, 149, 215, 170];
static S_5_0: [u8; 6] = [215, 149, 215, 160, 215, 146];
static S_5_1: [u8; 8] = [215, 169, 215, 144, 215, 164, 215, 152];
static S_5_2: [u8; 6] = [215, 148, 215, 178, 215, 152];
static S_5_3: [u8; 6] = [215, 167, 215, 178, 215, 152];
static S_5_4: [u8; 8] = [215, 153, 215, 167, 215, 178, 215, 152];
static S_5_5: [u8; 2] = [215, 156];
static S_6_0: [u8; 4] = [215, 153, 215, 146];
static S_6_1: [u8; 4] = [215, 153, 215, 167];
static S_6_2: [u8; 6] = [215, 147, 215, 153, 215, 167];
static S_6_3: [u8; 8] = [215, 160, 215, 147, 215, 153, 215, 167];
static S_6_4: [u8; 10] = [215, 162, 215, 160, 215, 147, 215, 153, 215, 167];
static S_6_5: [u8; 8] = [215, 145, 215, 156, 215, 153, 215, 167];
static S_6_6: [u8; 8] = [215, 146, 215, 156, 215, 153, 215, 167];
static S_6_7: [u8; 6] = [215, 160, 215, 153, 215, 167];
static S_6_8: [u8; 4] = [215, 153, 215, 169];
static G_NIKED: [u8; 3] = [255, 155, 6];
static G_VOWEL: [u8; 5] = [33, 2, 4, 0, 6];
static G_CONSONANT: [u8; 4] = [239, 254, 253, 131];
static A_0: [Among; 8] = [
    Among {
        s: &S_0_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_2,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_0_3,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_0_4,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_0_5,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_0_6,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_0_7,
        substring_i: 0,
        result: 8,
        function: 0,
    },
];
static A_1: [Among; 40] = [
    Among {
        s: &S_1_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_2,
        substring_i: 0,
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
        substring_i: 0,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_9,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_10,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_11,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_12,
        substring_i: -1,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_16,
        substring_i: 0,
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
        substring_i: 0,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_23,
        substring_i: 0,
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
        substring_i: 0,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_30,
        substring_i: 0,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_33,
        substring_i: -2,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_36,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_37,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_38,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_39,
        substring_i: 0,
        result: 1,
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
static A_3: [Among; 26] = [
    Among {
        s: &S_3_0,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_3_1,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_3_2,
        substring_i: -1,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_3_3,
        substring_i: -2,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_3_4,
        substring_i: 0,
        result: 23,
        function: 0,
    },
    Among {
        s: &S_3_5,
        substring_i: 0,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_3_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_7,
        substring_i: 0,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_3_8,
        substring_i: 0,
        result: 21,
        function: 0,
    },
    Among {
        s: &S_3_9,
        substring_i: 0,
        result: 20,
        function: 0,
    },
    Among {
        s: &S_3_10,
        substring_i: 0,
        result: 22,
        function: 0,
    },
    Among {
        s: &S_3_11,
        substring_i: 0,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_3_12,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_3_13,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_14,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_3_15,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_3_16,
        substring_i: 0,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_3_17,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_3_18,
        substring_i: 0,
        result: 25,
        function: 0,
    },
    Among {
        s: &S_3_19,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_3_20,
        substring_i: 0,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_3_21,
        substring_i: 0,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_3_22,
        substring_i: 0,
        result: 19,
        function: 0,
    },
    Among {
        s: &S_3_23,
        substring_i: 0,
        result: 24,
        function: 0,
    },
    Among {
        s: &S_3_24,
        substring_i: 0,
        result: 26,
        function: 0,
    },
    Among {
        s: &S_3_25,
        substring_i: 0,
        result: 17,
        function: 0,
    },
];
static A_4: [Among; 79] = [
    Among {
        s: &S_4_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_3,
        substring_i: -1,
        result: 31,
        function: 0,
    },
    Among {
        s: &S_4_4,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_5,
        substring_i: -1,
        result: 33,
        function: 0,
    },
    Among {
        s: &S_4_6,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_7,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_8,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_9,
        substring_i: -7,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_10,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_11,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_12,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_13,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_14,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_15,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_16,
        substring_i: -1,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_17,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_4_18,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_19,
        substring_i: -1,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_4_20,
        substring_i: -2,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_4_21,
        substring_i: -1,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_4_22,
        substring_i: -2,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_4_23,
        substring_i: -5,
        result: 27,
        function: 0,
    },
    Among {
        s: &S_4_24,
        substring_i: -6,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_4_25,
        substring_i: -7,
        result: 22,
        function: 0,
    },
    Among {
        s: &S_4_26,
        substring_i: -8,
        result: 25,
        function: 0,
    },
    Among {
        s: &S_4_27,
        substring_i: -9,
        result: 24,
        function: 0,
    },
    Among {
        s: &S_4_28,
        substring_i: -10,
        result: 26,
        function: 0,
    },
    Among {
        s: &S_4_29,
        substring_i: -11,
        result: 20,
        function: 0,
    },
    Among {
        s: &S_4_30,
        substring_i: -12,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_4_31,
        substring_i: -13,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_4_32,
        substring_i: -1,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_4_33,
        substring_i: -2,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_4_34,
        substring_i: -3,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_4_35,
        substring_i: -4,
        result: 19,
        function: 0,
    },
    Among {
        s: &S_4_36,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_37,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_38,
        substring_i: -7,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_39,
        substring_i: -21,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_4_40,
        substring_i: -22,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_4_41,
        substring_i: -23,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_4_42,
        substring_i: -24,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_43,
        substring_i: -1,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_4_44,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_45,
        substring_i: -3,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_4_46,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_47,
        substring_i: -5,
        result: 29,
        function: 0,
    },
    Among {
        s: &S_4_48,
        substring_i: -30,
        result: 23,
        function: 0,
    },
    Among {
        s: &S_4_49,
        substring_i: -31,
        result: 28,
        function: 0,
    },
    Among {
        s: &S_4_50,
        substring_i: -32,
        result: 30,
        function: 0,
    },
    Among {
        s: &S_4_51,
        substring_i: -33,
        result: 21,
        function: 0,
    },
    Among {
        s: &S_4_52,
        substring_i: -34,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_4_53,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_54,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_4_55,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_56,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_57,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_4_58,
        substring_i: -2,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_59,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_60,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_61,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_62,
        substring_i: -9,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_63,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_64,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_65,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_4_66,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_67,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_68,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_4_69,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_70,
        substring_i: -6,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_71,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_4_72,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_73,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_4_74,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_75,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_76,
        substring_i: -4,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_77,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_4_78,
        substring_i: 0,
        result: 32,
        function: 0,
    },
];
static A_5: [Among; 6] = [
    Among {
        s: &S_5_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_4,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_5,
        substring_i: 0,
        result: 2,
        function: 0,
    },
];
static A_6: [Among; 9] = [
    Among {
        s: &S_6_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_2,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_3,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_4,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_5,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_6,
        substring_i: -5,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_7,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_8,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];

fn r_prelude(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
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
        'l1: loop {
            v_2 = z.c;
            'lab1: {
                'l2: loop {
                    v_3 = z.c;
                    z.bra = z.c;
                    among_var = find_among(z, &A_0, None);
                    'lab2: {
                        if !(among_var != 0) {
                            break 'lab2;
                        }
                        z.ket = z.c;
                        'l3: {
                            match among_var {
                                1 => {
                                    {
                                        v_4 = z.c;
                                        'lab3: {
                                            if !(eq_s(z, 2, &S_0) != 0) {
                                                break 'lab3;
                                            }
                                            break 'lab2;
                                        }
                                        z.c = v_4;
                                    }
                                    {
                                        ret = slice_from_s(z, 2, &S_1);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                2 => {
                                    {
                                        v_5 = z.c;
                                        'lab4: {
                                            if !(eq_s(z, 2, &S_2) != 0) {
                                                break 'lab4;
                                            }
                                            break 'lab2;
                                        }
                                        z.c = v_5;
                                    }
                                    {
                                        ret = slice_from_s(z, 2, &S_3);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                3 => {
                                    {
                                        v_6 = z.c;
                                        'lab5: {
                                            if !(eq_s(z, 2, &S_4) != 0) {
                                                break 'lab5;
                                            }
                                            break 'lab2;
                                        }
                                        z.c = v_6;
                                    }
                                    {
                                        ret = slice_from_s(z, 2, &S_5);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                4 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_6);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                5 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_7);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                6 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_8);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                7 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_9);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                8 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_10);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                _ => {}
                            }
                        }
                        z.c = v_3;
                        break 'l2;
                    }
                    z.c = v_3;
                    {
                        ret = skip_utf8(&z.p, z.c, z.l, 1);
                        if (ret < 0) {
                            break 'lab1;
                        }
                        z.c = ret;
                    }
                }
                continue 'l1;
            }
            z.c = v_2;
            break 'l1;
        }
        z.c = v_1;
    }
    {
        v_7 = z.c;
        'l4: loop {
            v_8 = z.c;
            'lab7: {
                'l5: loop {
                    v_9 = z.c;
                    z.bra = z.c;
                    'lab8: {
                        if (in_grouping_u(z, &G_NIKED, 1456, 1474, 0) != 0) {
                            break 'lab8;
                        }
                        z.ket = z.c;
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        z.c = v_9;
                        break 'l5;
                    }
                    z.c = v_9;
                    {
                        ret = skip_utf8(&z.p, z.c, z.l, 1);
                        if (ret < 0) {
                            break 'lab7;
                        }
                        z.c = ret;
                    }
                }
                continue 'l4;
            }
            z.c = v_8;
            break 'l4;
        }
        z.c = v_7;
    }
    return 1;
}

fn r_mark_regions(z: &mut Z) -> i32 {
    let mut i_x: i32 = 0;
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
    z.x.i_p1 = z.l;
    {
        v_1 = z.c;
        z.bra = z.c;
        'lab0: {
            if !(eq_s(z, 4, &S_11) != 0) {
                z.c = v_1;
                break 'lab0;
            }
            z.ket = z.c;
            {
                v_2 = z.c;
                'lab1: {
                    'l1: loop {
                        v_3 = z.c;
                        'lab2: {
                            if !(eq_s(z, 4, &S_12) != 0) {
                                break 'lab2;
                            }
                            break 'l1;
                        }
                        z.c = v_3;
                        'lab3: {
                            if !(eq_s(z, 4, &S_13) != 0) {
                                break 'lab3;
                            }
                            break 'l1;
                        }
                        z.c = v_3;
                        if (z.c < z.l) {
                            break 'lab1;
                        }
                        break 'l1;
                    }
                    {
                        z.c = v_1;
                        break 'lab0;
                    }
                }
                z.c = v_2;
            }
            {
                ret = slice_from_s(z, 2, &S_14);
                if (ret < 0) {
                    return ret;
                }
            }
        }
    }
    {
        v_4 = z.c;
        'lab4: {
            if !(find_among(z, &A_1, None) != 0) {
                z.c = v_4;
                break 'lab4;
            }
            'l2: loop {
                v_5 = z.c;
                'lab5: {
                    {
                        v_6 = z.c;
                        'l3: loop {
                            v_7 = z.c;
                            'lab6: {
                                if !(eq_s(z, 8, &S_15) != 0) {
                                    break 'lab6;
                                }
                                break 'l3;
                            }
                            z.c = v_7;
                            'lab7: {
                                if !(eq_s(z, 8, &S_16) != 0) {
                                    break 'lab7;
                                }
                                break 'l3;
                            }
                            z.c = v_7;
                            if !(eq_s(z, 8, &S_17) != 0) {
                                break 'lab5;
                            }
                            break 'l3;
                        }
                        if (z.c < z.l) {
                            break 'lab5;
                        }
                        z.c = v_6;
                    }
                    break 'l2;
                }
                z.c = v_5;
                'lab8: {
                    {
                        v_8 = z.c;
                        if !(eq_s(z, 8, &S_18) != 0) {
                            break 'lab8;
                        }
                        z.c = v_8;
                    }
                    break 'l2;
                }
                z.c = v_5;
                z.bra = z.c;
                'lab9: {
                    if !(eq_s(z, 4, &S_19) != 0) {
                        break 'lab9;
                    }
                    z.ket = z.c;
                    {
                        ret = slice_from_s(z, 2, &S_20);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l2;
                }
                z.c = v_5;
                z.bra = z.c;
                if !(eq_s(z, 4, &S_21) != 0) {
                    z.c = v_4;
                    break 'lab4;
                }
                z.ket = z.c;
                {
                    ret = slice_from_s(z, 3, &S_22);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l2;
            }
        }
    }
    {
        v_9 = z.c;
        {
            ret = skip_utf8(&z.p, z.c, z.l, 3);
            if (ret < 0) {
                return 0;
            }
            z.c = ret;
        }
        i_x = z.c;
        z.c = v_9;
    }
    {
        v_10 = z.c;
        'lab10: {
            if (((z.c + 5) >= z.l)
                || (((z.p[(z.c + 5) as usize] as i32) != 169)
                    && ((z.p[(z.c + 5) as usize] as i32) != 168)))
            {
                z.c = v_10;
                break 'lab10;
            }
            if !(find_among(z, &A_2, None) != 0) {
                z.c = v_10;
                break 'lab10;
            }
        }
    }
    {
        v_11 = z.c;
        'lab11: {
            if (in_grouping_u(z, &G_CONSONANT, 1489, 1520, 0) != 0) {
                break 'lab11;
            }
            if (in_grouping_u(z, &G_CONSONANT, 1489, 1520, 0) != 0) {
                break 'lab11;
            }
            if (in_grouping_u(z, &G_CONSONANT, 1489, 1520, 0) != 0) {
                break 'lab11;
            }
            z.x.i_p1 = z.c;
            return 0;
        }
        z.c = v_11;
    }
    {
        ret = out_grouping_u(z, &G_VOWEL, 1488, 1522, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    if (in_grouping_u(z, &G_VOWEL, 1488, 1522, 1) < 0) {
        return 0;
    }
    z.x.i_p1 = z.c;
    'lab12: {
        if (z.x.i_p1 >= i_x) {
            break 'lab12;
        }
        z.x.i_p1 = i_x;
    }
    return 1;
}

fn r_R1(z: &mut Z) -> i32 {
    return ((z.x.i_p1 <= z.c) as i32);
}

fn r_R1plus3(z: &mut Z) -> i32 {
    return ((z.x.i_p1 <= (z.c + 6)) as i32);
}

fn r_standard_suffix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_10: i32 = 0;
    let mut v_11: i32 = 0;
    let mut v_12: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    let mut v_8: i32 = 0;
    let mut v_9: i32 = 0;
    {
        v_1 = (z.l - z.c);
        z.ket = z.c;
        among_var = find_among_b(z, &A_4, None);
        'lab0: {
            if !(among_var != 0) {
                break 'lab0;
            }
            z.bra = z.c;
            'l1: {
                match among_var {
                    1 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    2 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_from_s(z, 4, &S_23);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    3 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        z.ket = z.c;
                        among_var = find_among_b(z, &A_3, None);
                        if !(among_var != 0) {
                            break 'lab0;
                        }
                        z.bra = z.c;
                        'l2: {
                            match among_var {
                                1 => {
                                    {
                                        ret = slice_from_s(z, 4, &S_24);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                2 => {
                                    {
                                        ret = slice_from_s(z, 6, &S_25);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                3 => {
                                    {
                                        ret = slice_from_s(z, 6, &S_26);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                4 => {
                                    {
                                        ret = slice_from_s(z, 6, &S_27);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                5 => {
                                    {
                                        ret = slice_from_s(z, 6, &S_28);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                6 => {
                                    {
                                        ret = slice_from_s(z, 6, &S_29);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                7 => {
                                    {
                                        ret = slice_from_s(z, 8, &S_30);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                8 => {
                                    {
                                        ret = slice_from_s(z, 6, &S_31);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                9 => {
                                    {
                                        ret = slice_from_s(z, 8, &S_32);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                10 => {
                                    {
                                        ret = slice_from_s(z, 6, &S_33);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                11 => {
                                    {
                                        ret = slice_from_s(z, 6, &S_34);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                12 => {
                                    {
                                        ret = slice_from_s(z, 8, &S_35);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                13 => {
                                    {
                                        ret = slice_from_s(z, 8, &S_36);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                14 => {
                                    {
                                        ret = slice_from_s(z, 8, &S_37);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                15 => {
                                    {
                                        ret = slice_from_s(z, 8, &S_38);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                16 => {
                                    {
                                        ret = slice_from_s(z, 8, &S_39);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                17 => {
                                    {
                                        ret = slice_from_s(z, 8, &S_40);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                18 => {
                                    {
                                        ret = slice_from_s(z, 8, &S_41);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                19 => {
                                    {
                                        ret = slice_from_s(z, 10, &S_42);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                20 => {
                                    {
                                        ret = slice_from_s(z, 10, &S_43);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                21 => {
                                    {
                                        ret = slice_from_s(z, 10, &S_44);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                22 => {
                                    {
                                        ret = slice_from_s(z, 6, &S_45);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                23 => {
                                    {
                                        ret = slice_from_s(z, 6, &S_46);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                24 => {
                                    {
                                        ret = slice_from_s(z, 12, &S_47);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                25 => {
                                    {
                                        ret = slice_from_s(z, 6, &S_48);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                26 => {
                                    {
                                        ret = slice_from_s(z, 8, &S_49);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                _ => {}
                            }
                        }
                        break 'l1;
                    }
                    4 => {
                        'l3: loop {
                            v_2 = (z.l - z.c);
                            'lab1: {
                                {
                                    ret = r_R1(z);
                                    if (ret == 0) {
                                        break 'lab1;
                                    }
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                {
                                    ret = slice_del(z);
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                break 'l3;
                            }
                            z.c = (z.l - v_2);
                            {
                                ret = slice_from_s(z, 2, &S_50);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l3;
                        }
                        z.ket = z.c;
                        if !(eq_s_b(z, 8, &S_51) != 0) {
                            break 'lab0;
                        }
                        {
                            v_3 = (z.l - z.c);
                            'lab2: {
                                if !(eq_s_b(z, 4, &S_52) != 0) {
                                    z.c = (z.l - v_3);
                                    break 'lab2;
                                }
                            }
                        }
                        z.bra = z.c;
                        {
                            ret = slice_from_s(z, 10, &S_53);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    5 => {
                        {
                            ret = slice_from_s(z, 4, &S_54);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    6 => {
                        {
                            ret = slice_from_s(z, 6, &S_55);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    7 => {
                        {
                            ret = slice_from_s(z, 8, &S_56);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    8 => {
                        {
                            ret = slice_from_s(z, 6, &S_57);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    9 => {
                        {
                            ret = slice_from_s(z, 6, &S_58);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    10 => {
                        {
                            ret = slice_from_s(z, 6, &S_59);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    11 => {
                        {
                            ret = slice_from_s(z, 6, &S_60);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    12 => {
                        {
                            ret = slice_from_s(z, 8, &S_61);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    13 => {
                        {
                            ret = slice_from_s(z, 6, &S_62);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    14 => {
                        {
                            ret = slice_from_s(z, 8, &S_63);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    15 => {
                        {
                            ret = slice_from_s(z, 6, &S_64);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    16 => {
                        {
                            ret = slice_from_s(z, 6, &S_65);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    17 => {
                        {
                            ret = slice_from_s(z, 8, &S_66);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    18 => {
                        {
                            ret = slice_from_s(z, 8, &S_67);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    19 => {
                        {
                            ret = slice_from_s(z, 8, &S_68);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    20 => {
                        {
                            ret = slice_from_s(z, 8, &S_69);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    21 => {
                        {
                            ret = slice_from_s(z, 8, &S_70);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    22 => {
                        {
                            ret = slice_from_s(z, 8, &S_71);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    23 => {
                        {
                            ret = slice_from_s(z, 10, &S_72);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    24 => {
                        {
                            ret = slice_from_s(z, 10, &S_73);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    25 => {
                        {
                            ret = slice_from_s(z, 10, &S_74);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    26 => {
                        {
                            ret = slice_from_s(z, 6, &S_75);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    27 => {
                        {
                            ret = slice_from_s(z, 6, &S_76);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    28 => {
                        {
                            ret = slice_from_s(z, 12, &S_77);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    29 => {
                        {
                            ret = slice_from_s(z, 6, &S_78);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    30 => {
                        {
                            ret = slice_from_s(z, 8, &S_79);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    31 => {
                        {
                            ret = slice_from_s(z, 10, &S_80);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    32 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_from_s(z, 2, &S_81);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    33 => {
                        'l4: loop {
                            v_4 = (z.l - z.c);
                            'lab3: {
                                'l5: loop {
                                    v_5 = (z.l - z.c);
                                    'lab4: {
                                        if !(eq_s_b(z, 2, &S_82) != 0) {
                                            break 'lab4;
                                        }
                                        break 'l5;
                                    }
                                    z.c = (z.l - v_5);
                                    if !(eq_s_b(z, 2, &S_83) != 0) {
                                        break 'lab3;
                                    }
                                    break 'l5;
                                }
                                {
                                    v_6 = (z.l - z.c);
                                    'lab5: {
                                        {
                                            ret = r_R1plus3(z);
                                            if (ret == 0) {
                                                z.c = (z.l - v_6);
                                                break 'lab5;
                                            }
                                            if (ret < 0) {
                                                return ret;
                                            }
                                        }
                                        {
                                            ret = slice_from_s(z, 4, &S_84);
                                            if (ret < 0) {
                                                return ret;
                                            }
                                        }
                                    }
                                }
                                break 'l4;
                            }
                            z.c = (z.l - v_4);
                            {
                                ret = r_R1(z);
                                if (ret == 0) {
                                    break 'lab0;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l4;
                        }
                        break 'l1;
                    }
                    _ => {}
                }
            }
        }
        z.c = (z.l - v_1);
    }
    {
        v_7 = (z.l - z.c);
        z.ket = z.c;
        'lab6: {
            if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 4))
                || !(((285474816 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
            {
                break 'lab6;
            }
            among_var = find_among_b(z, &A_5, None);
            if !(among_var != 0) {
                break 'lab6;
            }
            z.bra = z.c;
            'l6: {
                match among_var {
                    1 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab6;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l6;
                    }
                    2 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab6;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        if (in_grouping_b_u(z, &G_CONSONANT, 1489, 1520, 0) != 0) {
                            break 'lab6;
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l6;
                    }
                    _ => {}
                }
            }
        }
        z.c = (z.l - v_7);
    }
    {
        v_8 = (z.l - z.c);
        z.ket = z.c;
        among_var = find_among_b(z, &A_6, None);
        'lab7: {
            if !(among_var != 0) {
                break 'lab7;
            }
            z.bra = z.c;
            'l7: {
                match among_var {
                    1 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab7;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l7;
                    }
                    _ => {}
                }
            }
        }
        z.c = (z.l - v_8);
    }
    {
        v_9 = (z.l - z.c);
        'l8: loop {
            v_10 = (z.l - z.c);
            'lab9: {
                'l9: loop {
                    v_11 = (z.l - z.c);
                    z.ket = z.c;
                    'lab10: {
                        'l10: loop {
                            v_12 = (z.l - z.c);
                            'lab11: {
                                if !(eq_s_b(z, 2, &S_85) != 0) {
                                    break 'lab11;
                                }
                                break 'l10;
                            }
                            z.c = (z.l - v_12);
                            if !(eq_s_b(z, 3, &S_86) != 0) {
                                break 'lab10;
                            }
                            break 'l10;
                        }
                        z.bra = z.c;
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        z.c = (z.l - v_11);
                        break 'l9;
                    }
                    z.c = (z.l - v_11);
                    {
                        ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                        if (ret < 0) {
                            break 'lab9;
                        }
                        z.c = ret;
                    }
                }
                continue 'l8;
            }
            z.c = (z.l - v_10);
            break 'l8;
        }
        z.c = (z.l - v_9);
    }
    return 1;
}

pub fn stem(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        ret = r_prelude(z);
        if (ret < 0) {
            return ret;
        }
    }
    {
        v_1 = z.c;
        {
            ret = r_mark_regions(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_1;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        ret = r_standard_suffix(z);
        if (ret < 0) {
            return ret;
        }
    }
    z.c = z.lb;
    return 1;
}
