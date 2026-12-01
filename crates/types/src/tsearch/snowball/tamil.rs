//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_tamil.c`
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
    pub b_found_vetrumai_urupu: i32,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 3] = [224, 174, 147];
static S_1: [u8; 3] = [224, 174, 146];
static S_2: [u8; 3] = [224, 174, 137];
static S_3: [u8; 3] = [224, 174, 138];
static S_4: [u8; 3] = [224, 174, 142];
static S_5: [u8; 3] = [224, 175, 141];
static S_6: [u8; 6] = [224, 174, 179, 224, 175, 141];
static S_7: [u8; 6] = [224, 174, 178, 224, 175, 141];
static S_8: [u8; 6] = [224, 174, 159, 224, 175, 129];
static S_9: [u8; 3] = [224, 175, 136];
static S_10: [u8; 6] = [224, 174, 174, 224, 175, 141];
static S_11: [u8; 3] = [224, 175, 141];
static S_12: [u8; 6] = [224, 174, 174, 224, 175, 141];
static S_13: [u8; 3] = [224, 175, 141];
static S_14: [u8; 3] = [224, 175, 141];
static S_15: [u8; 3] = [224, 175, 141];
static S_16: [u8; 3] = [224, 175, 141];
static S_17: [u8; 9] = [224, 175, 129, 224, 174, 153, 224, 175, 141];
static S_18: [u8; 3] = [224, 175, 141];
static S_19: [u8; 6] = [224, 174, 178, 224, 175, 141];
static S_20: [u8; 6] = [224, 174, 179, 224, 175, 141];
static S_21: [u8; 3] = [224, 175, 141];
static S_22: [u8; 9] = [224, 175, 129, 224, 174, 174, 224, 175, 141];
static S_23: [u8; 3] = [224, 175, 141];
static S_24: [u8; 3] = [224, 175, 141];
static S_25: [u8; 3] = [224, 175, 141];
static S_26: [u8; 3] = [224, 175, 141];
static S_27: [u8; 3] = [224, 174, 174];
static S_28: [u8; 3] = [224, 175, 141];
static S_29: [u8; 3] = [224, 175, 141];
static S_30: [u8; 3] = [224, 175, 141];
static S_31: [u8; 3] = [224, 174, 191];
static S_32: [u8; 3] = [224, 175, 136];
static S_33: [u8; 3] = [224, 175, 141];
static S_34: [u8; 3] = [224, 175, 141];
static S_35: [u8; 9] = [224, 174, 191, 224, 174, 169, 224, 175, 141];
static S_36: [u8; 3] = [224, 175, 141];
static S_37: [u8; 3] = [224, 174, 154];
static S_38: [u8; 3] = [224, 175, 141];
static S_39: [u8; 3] = [224, 175, 141];
static S_40: [u8; 3] = [224, 175, 141];
static S_0_0: [u8; 6] = [224, 174, 181, 224, 175, 129];
static S_0_1: [u8; 6] = [224, 174, 181, 224, 175, 130];
static S_0_2: [u8; 6] = [224, 174, 181, 224, 175, 138];
static S_0_3: [u8; 6] = [224, 174, 181, 224, 175, 139];
static S_1_0: [u8; 3] = [224, 174, 149];
static S_1_1: [u8; 3] = [224, 174, 153];
static S_1_2: [u8; 3] = [224, 174, 154];
static S_1_3: [u8; 3] = [224, 174, 158];
static S_1_4: [u8; 3] = [224, 174, 164];
static S_1_5: [u8; 3] = [224, 174, 168];
static S_1_6: [u8; 3] = [224, 174, 170];
static S_1_7: [u8; 3] = [224, 174, 174];
static S_1_8: [u8; 3] = [224, 174, 175];
static S_1_9: [u8; 3] = [224, 174, 181];
static S_2_0: [u8; 3] = [224, 175, 128];
static S_2_1: [u8; 3] = [224, 175, 136];
static S_2_2: [u8; 3] = [224, 174, 191];
static S_3_0: [u8; 3] = [224, 175, 128];
static S_3_1: [u8; 3] = [224, 175, 129];
static S_3_2: [u8; 3] = [224, 175, 130];
static S_3_3: [u8; 3] = [224, 175, 134];
static S_3_4: [u8; 3] = [224, 175, 135];
static S_3_5: [u8; 3] = [224, 175, 136];
static S_3_6: [u8; 3] = [224, 174, 190];
static S_3_7: [u8; 3] = [224, 174, 191];
static S_4_1: [u8; 3] = [224, 175, 136];
static S_4_2: [u8; 3] = [224, 175, 141];
static S_5_0: [u8; 6] = [224, 174, 169, 224, 175, 129];
static S_5_1: [u8; 9] = [224, 175, 129, 224, 174, 149, 224, 175, 141];
static S_5_2: [u8; 15] = [
    224, 175, 129, 224, 174, 149, 224, 175, 141, 224, 174, 149, 224, 175, 141,
];
static S_5_3: [u8; 12] = [224, 174, 159, 224, 175, 141, 224, 174, 149, 224, 175, 141];
static S_5_4: [u8; 12] = [224, 174, 177, 224, 175, 141, 224, 174, 149, 224, 175, 141];
static S_5_5: [u8; 6] = [224, 174, 153, 224, 175, 141];
static S_5_6: [u8; 12] = [224, 174, 159, 224, 175, 141, 224, 174, 159, 224, 175, 141];
static S_5_7: [u8; 12] = [224, 174, 164, 224, 175, 141, 224, 174, 164, 224, 175, 141];
static S_5_8: [u8; 12] = [224, 174, 168, 224, 175, 141, 224, 174, 164, 224, 175, 141];
static S_5_9: [u8; 6] = [224, 174, 168, 224, 175, 141];
static S_5_10: [u8; 12] = [224, 174, 159, 224, 175, 141, 224, 174, 170, 224, 175, 141];
static S_5_11: [u8; 6] = [224, 174, 175, 224, 175, 141];
static S_5_12: [u8; 12] = [224, 174, 169, 224, 175, 141, 224, 174, 177, 224, 175, 141];
static S_5_13: [u8; 6] = [224, 174, 181, 224, 175, 141];
static S_5_14: [u8; 9] = [224, 174, 168, 224, 175, 141, 224, 174, 164];
static S_5_15: [u8; 3] = [224, 174, 175];
static S_5_16: [u8; 3] = [224, 174, 181];
static S_6_0: [u8; 3] = [224, 174, 149];
static S_6_1: [u8; 3] = [224, 174, 154];
static S_6_2: [u8; 3] = [224, 174, 159];
static S_6_3: [u8; 3] = [224, 174, 164];
static S_6_4: [u8; 3] = [224, 174, 170];
static S_6_5: [u8; 3] = [224, 174, 177];
static S_7_0: [u8; 3] = [224, 174, 149];
static S_7_1: [u8; 3] = [224, 174, 154];
static S_7_2: [u8; 3] = [224, 174, 159];
static S_7_3: [u8; 3] = [224, 174, 164];
static S_7_4: [u8; 3] = [224, 174, 170];
static S_7_5: [u8; 3] = [224, 174, 177];
static S_8_0: [u8; 3] = [224, 174, 158];
static S_8_1: [u8; 3] = [224, 174, 163];
static S_8_2: [u8; 3] = [224, 174, 168];
static S_8_3: [u8; 3] = [224, 174, 169];
static S_8_4: [u8; 3] = [224, 174, 174];
static S_8_5: [u8; 3] = [224, 174, 175];
static S_8_6: [u8; 3] = [224, 174, 176];
static S_8_7: [u8; 3] = [224, 174, 178];
static S_8_8: [u8; 3] = [224, 174, 179];
static S_8_9: [u8; 3] = [224, 174, 180];
static S_8_10: [u8; 3] = [224, 174, 181];
static S_9_0: [u8; 3] = [224, 175, 128];
static S_9_1: [u8; 3] = [224, 175, 129];
static S_9_2: [u8; 3] = [224, 175, 130];
static S_9_3: [u8; 3] = [224, 175, 134];
static S_9_4: [u8; 3] = [224, 175, 135];
static S_9_5: [u8; 3] = [224, 175, 136];
static S_9_6: [u8; 3] = [224, 175, 141];
static S_9_7: [u8; 3] = [224, 174, 190];
static S_9_8: [u8; 3] = [224, 174, 191];
static S_10_0: [u8; 3] = [224, 174, 133];
static S_10_1: [u8; 3] = [224, 174, 135];
static S_10_2: [u8; 3] = [224, 174, 137];
static S_11_0: [u8; 3] = [224, 174, 149];
static S_11_1: [u8; 3] = [224, 174, 153];
static S_11_2: [u8; 3] = [224, 174, 154];
static S_11_3: [u8; 3] = [224, 174, 158];
static S_11_4: [u8; 3] = [224, 174, 164];
static S_11_5: [u8; 3] = [224, 174, 168];
static S_11_6: [u8; 3] = [224, 174, 170];
static S_11_7: [u8; 3] = [224, 174, 174];
static S_11_8: [u8; 3] = [224, 174, 175];
static S_11_9: [u8; 3] = [224, 174, 181];
static S_12_0: [u8; 3] = [224, 174, 149];
static S_12_1: [u8; 3] = [224, 174, 154];
static S_12_2: [u8; 3] = [224, 174, 159];
static S_12_3: [u8; 3] = [224, 174, 164];
static S_12_4: [u8; 3] = [224, 174, 170];
static S_12_5: [u8; 3] = [224, 174, 177];
static S_13_0: [u8; 9] = [224, 174, 149, 224, 174, 179, 224, 175, 141];
static S_13_1: [u8; 18] = [
    224, 175, 129, 224, 174, 153, 224, 175, 141, 224, 174, 149, 224, 174, 179, 224, 175, 141,
];
static S_13_2: [u8; 15] = [
    224, 174, 159, 224, 175, 141, 224, 174, 149, 224, 174, 179, 224, 175, 141,
];
static S_13_3: [u8; 15] = [
    224, 174, 177, 224, 175, 141, 224, 174, 149, 224, 174, 179, 224, 175, 141,
];
static S_14_0: [u8; 3] = [224, 175, 135];
static S_14_1: [u8; 3] = [224, 175, 139];
static S_14_2: [u8; 3] = [224, 174, 190];
static S_15_0: [u8; 6] = [224, 174, 170, 224, 174, 191];
static S_15_1: [u8; 6] = [224, 174, 181, 224, 174, 191];
static S_16_0: [u8; 3] = [224, 175, 128];
static S_16_1: [u8; 3] = [224, 175, 129];
static S_16_2: [u8; 3] = [224, 175, 130];
static S_16_3: [u8; 3] = [224, 175, 134];
static S_16_4: [u8; 3] = [224, 175, 135];
static S_16_5: [u8; 3] = [224, 175, 136];
static S_16_6: [u8; 3] = [224, 174, 190];
static S_16_7: [u8; 3] = [224, 174, 191];
static S_17_0: [u8; 15] = [
    224, 174, 170, 224, 174, 159, 224, 175, 141, 224, 174, 159, 224, 175, 129,
];
static S_17_1: [u8; 18] = [
    224, 174, 181, 224, 174, 191, 224, 174, 159, 224, 175, 141, 224, 174, 159, 224, 175, 129,
];
static S_17_2: [u8; 9] = [224, 174, 170, 224, 174, 159, 224, 175, 129];
static S_17_3: [u8; 12] = [224, 174, 181, 224, 174, 191, 224, 174, 159, 224, 175, 129];
static S_17_4: [u8; 18] = [
    224, 174, 170, 224, 174, 159, 224, 175, 141, 224, 174, 159, 224, 174, 164, 224, 175, 129,
];
static S_17_5: [u8; 15] = [
    224, 175, 134, 224, 174, 169, 224, 175, 141, 224, 174, 177, 224, 175, 129,
];
static S_17_6: [u8; 9] = [224, 175, 129, 224, 174, 159, 224, 175, 136];
static S_17_7: [u8; 15] = [
    224, 174, 191, 224, 174, 178, 224, 175, 141, 224, 174, 178, 224, 175, 136,
];
static S_17_8: [u8; 12] = [224, 175, 129, 224, 174, 159, 224, 174, 169, 224, 175, 141];
static S_17_9: [u8; 15] = [
    224, 175, 134, 224, 174, 169, 224, 175, 129, 224, 174, 174, 224, 175, 141,
];
static S_17_10: [u8; 12] = [224, 174, 191, 224, 174, 159, 224, 174, 174, 224, 175, 141];
static S_17_11: [u8; 21] = [
    224, 175, 134, 224, 174, 178, 224, 175, 141, 224, 174, 178, 224, 174, 190, 224, 174, 174, 224,
    175, 141,
];
static S_17_12: [u8; 12] = [224, 174, 170, 224, 174, 159, 224, 175, 141, 224, 174, 159];
static S_17_13: [u8; 15] = [
    224, 174, 170, 224, 174, 159, 224, 175, 141, 224, 174, 159, 224, 174, 163,
];
static S_17_14: [u8; 6] = [224, 175, 134, 224, 174, 169];
static S_17_15: [u8; 9] = [224, 174, 164, 224, 174, 190, 224, 174, 169];
static S_17_16: [u8; 18] = [
    224, 174, 170, 224, 174, 159, 224, 174, 191, 224, 174, 164, 224, 174, 190, 224, 174, 169,
];
static S_17_17: [u8; 12] = [224, 175, 129, 224, 174, 159, 224, 175, 136, 224, 174, 175];
static S_17_18: [u8; 12] = [224, 174, 190, 224, 174, 149, 224, 174, 191, 224, 174, 175];
static S_17_19: [u8; 15] = [
    224, 174, 149, 224, 175, 129, 224, 174, 176, 224, 174, 191, 224, 174, 175,
];
static S_17_20: [u8; 9] = [224, 174, 178, 224, 175, 141, 224, 174, 178];
static S_17_21: [u8; 12] = [224, 175, 129, 224, 174, 179, 224, 175, 141, 224, 174, 179];
static S_17_22: [u8; 9] = [224, 174, 190, 224, 174, 149, 224, 174, 191];
static S_17_23: [u8; 9] = [224, 174, 170, 224, 174, 159, 224, 174, 191];
static S_17_24: [u8; 15] = [
    224, 174, 191, 224, 174, 169, 224, 175, 141, 224, 174, 177, 224, 174, 191,
];
static S_17_25: [u8; 15] = [
    224, 174, 170, 224, 174, 177, 224, 175, 141, 224, 174, 177, 224, 174, 191,
];
static S_18_0: [u8; 3] = [224, 175, 128];
static S_18_1: [u8; 3] = [224, 175, 129];
static S_18_2: [u8; 3] = [224, 175, 130];
static S_18_3: [u8; 3] = [224, 175, 134];
static S_18_4: [u8; 3] = [224, 175, 135];
static S_18_5: [u8; 3] = [224, 175, 136];
static S_18_6: [u8; 3] = [224, 174, 190];
static S_18_7: [u8; 3] = [224, 174, 191];
static S_19_0: [u8; 3] = [224, 175, 128];
static S_19_1: [u8; 3] = [224, 175, 129];
static S_19_2: [u8; 3] = [224, 175, 130];
static S_19_3: [u8; 3] = [224, 175, 134];
static S_19_4: [u8; 3] = [224, 175, 135];
static S_19_5: [u8; 3] = [224, 175, 136];
static S_19_6: [u8; 3] = [224, 174, 190];
static S_19_7: [u8; 3] = [224, 174, 191];
static S_20_0: [u8; 3] = [224, 175, 128];
static S_20_1: [u8; 9] = [224, 175, 138, 224, 174, 159, 224, 175, 129];
static S_20_2: [u8; 9] = [224, 175, 139, 224, 174, 159, 224, 175, 129];
static S_20_3: [u8; 6] = [224, 174, 164, 224, 175, 129];
static S_20_4: [u8; 21] = [
    224, 174, 191, 224, 174, 176, 224, 175, 129, 224, 174, 168, 224, 175, 141, 224, 174, 164, 224,
    175, 129,
];
static S_20_5: [u8; 15] = [
    224, 174, 191, 224, 174, 169, 224, 175, 141, 224, 174, 177, 224, 175, 129,
];
static S_20_6: [u8; 9] = [224, 175, 129, 224, 174, 159, 224, 175, 136];
static S_20_7: [u8; 6] = [224, 174, 169, 224, 175, 136];
static S_20_8: [u8; 9] = [224, 174, 149, 224, 174, 163, 224, 175, 141];
static S_20_9: [u8; 12] = [224, 174, 174, 224, 175, 129, 224, 174, 169, 224, 175, 141];
static S_20_10: [u8; 9] = [224, 174, 191, 224, 174, 169, 224, 175, 141];
static S_20_11: [u8; 12] = [224, 174, 191, 224, 174, 159, 224, 174, 174, 224, 175, 141];
static S_20_12: [u8; 12] = [224, 174, 174, 224, 175, 135, 224, 174, 177, 224, 175, 141];
static S_20_13: [u8; 9] = [224, 174, 191, 224, 174, 177, 224, 175, 141];
static S_20_14: [u8; 6] = [224, 174, 178, 224, 175, 141];
static S_20_15: [u8; 12] = [224, 174, 174, 224, 175, 135, 224, 174, 178, 224, 175, 141];
static S_20_16: [u8; 12] = [224, 174, 190, 224, 174, 174, 224, 174, 178, 224, 175, 141];
static S_20_17: [u8; 9] = [224, 174, 190, 224, 174, 178, 224, 175, 141];
static S_20_18: [u8; 9] = [224, 174, 191, 224, 174, 178, 224, 175, 141];
static S_20_19: [u8; 9] = [224, 175, 129, 224, 174, 179, 224, 175, 141];
static S_20_20: [u8; 12] = [224, 174, 149, 224, 175, 128, 224, 174, 180, 224, 175, 141];
static S_20_21: [u8; 9] = [224, 174, 181, 224, 174, 191, 224, 174, 159];
static S_21_0: [u8; 3] = [224, 174, 149];
static S_21_1: [u8; 3] = [224, 174, 154];
static S_21_2: [u8; 3] = [224, 174, 159];
static S_21_3: [u8; 3] = [224, 174, 164];
static S_21_4: [u8; 3] = [224, 174, 170];
static S_21_5: [u8; 3] = [224, 174, 177];
static S_22_0: [u8; 3] = [224, 174, 149];
static S_22_1: [u8; 3] = [224, 174, 154];
static S_22_2: [u8; 3] = [224, 174, 159];
static S_22_3: [u8; 3] = [224, 174, 164];
static S_22_4: [u8; 3] = [224, 174, 170];
static S_22_5: [u8; 3] = [224, 174, 177];
static S_23_0: [u8; 3] = [224, 174, 133];
static S_23_1: [u8; 3] = [224, 174, 134];
static S_23_2: [u8; 3] = [224, 174, 135];
static S_23_3: [u8; 3] = [224, 174, 136];
static S_23_4: [u8; 3] = [224, 174, 137];
static S_23_5: [u8; 3] = [224, 174, 138];
static S_23_6: [u8; 3] = [224, 174, 142];
static S_23_7: [u8; 3] = [224, 174, 143];
static S_23_8: [u8; 3] = [224, 174, 144];
static S_23_9: [u8; 3] = [224, 174, 146];
static S_23_10: [u8; 3] = [224, 174, 147];
static S_23_11: [u8; 3] = [224, 174, 148];
static S_24_0: [u8; 3] = [224, 175, 128];
static S_24_1: [u8; 3] = [224, 175, 129];
static S_24_2: [u8; 3] = [224, 175, 130];
static S_24_3: [u8; 3] = [224, 175, 134];
static S_24_4: [u8; 3] = [224, 175, 135];
static S_24_5: [u8; 3] = [224, 175, 136];
static S_24_6: [u8; 3] = [224, 174, 190];
static S_24_7: [u8; 3] = [224, 174, 191];
static S_25_0: [u8; 6] = [224, 174, 149, 224, 175, 129];
static S_25_1: [u8; 9] = [224, 174, 170, 224, 174, 159, 224, 175, 129];
static S_25_2: [u8; 6] = [224, 174, 164, 224, 175, 129];
static S_25_3: [u8; 15] = [
    224, 174, 191, 224, 174, 177, 224, 175, 141, 224, 174, 177, 224, 175, 129,
];
static S_25_4: [u8; 6] = [224, 174, 169, 224, 175, 136];
static S_25_5: [u8; 6] = [224, 174, 181, 224, 175, 136];
static S_25_6: [u8; 12] = [224, 174, 169, 224, 175, 134, 224, 174, 169, 224, 175, 141];
static S_25_7: [u8; 9] = [224, 175, 135, 224, 174, 169, 224, 175, 141];
static S_25_8: [u8; 9] = [224, 174, 169, 224, 174, 169, 224, 175, 141];
static S_25_9: [u8; 9] = [224, 174, 170, 224, 174, 169, 224, 175, 141];
static S_25_10: [u8; 9] = [224, 174, 181, 224, 174, 169, 224, 175, 141];
static S_25_11: [u8; 9] = [224, 174, 190, 224, 174, 169, 224, 175, 141];
static S_25_12: [u8; 12] = [224, 174, 169, 224, 174, 190, 224, 174, 169, 224, 175, 141];
static S_25_13: [u8; 12] = [224, 174, 174, 224, 174, 191, 224, 174, 169, 224, 175, 141];
static S_25_14: [u8; 12] = [224, 174, 149, 224, 175, 129, 224, 174, 174, 224, 175, 141];
static S_25_15: [u8; 12] = [224, 174, 159, 224, 175, 129, 224, 174, 174, 224, 175, 141];
static S_25_16: [u8; 12] = [224, 174, 164, 224, 175, 129, 224, 174, 174, 224, 175, 141];
static S_25_17: [u8; 12] = [224, 174, 177, 224, 175, 129, 224, 174, 174, 224, 175, 141];
static S_25_18: [u8; 9] = [224, 175, 134, 224, 174, 174, 224, 175, 141];
static S_25_19: [u8; 9] = [224, 175, 135, 224, 174, 174, 224, 175, 141];
static S_25_20: [u8; 9] = [224, 175, 139, 224, 174, 174, 224, 175, 141];
static S_25_21: [u8; 9] = [224, 174, 169, 224, 174, 174, 224, 175, 141];
static S_25_22: [u8; 9] = [224, 174, 170, 224, 174, 174, 224, 175, 141];
static S_25_23: [u8; 9] = [224, 174, 190, 224, 174, 174, 224, 175, 141];
static S_25_24: [u8; 9] = [224, 174, 190, 224, 174, 175, 224, 175, 141];
static S_25_25: [u8; 9] = [224, 175, 128, 224, 174, 176, 224, 175, 141];
static S_25_26: [u8; 9] = [224, 174, 169, 224, 174, 176, 224, 175, 141];
static S_25_27: [u8; 9] = [224, 174, 170, 224, 174, 176, 224, 175, 141];
static S_25_28: [u8; 12] = [224, 175, 128, 224, 174, 175, 224, 174, 176, 224, 175, 141];
static S_25_29: [u8; 9] = [224, 174, 181, 224, 174, 176, 224, 175, 141];
static S_25_30: [u8; 9] = [224, 174, 190, 224, 174, 176, 224, 175, 141];
static S_25_31: [u8; 12] = [224, 174, 169, 224, 174, 190, 224, 174, 176, 224, 175, 141];
static S_25_32: [u8; 12] = [224, 174, 174, 224, 174, 190, 224, 174, 176, 224, 175, 141];
static S_25_33: [u8; 24] = [
    224, 174, 149, 224, 175, 138, 224, 174, 163, 224, 175, 141, 224, 174, 159, 224, 174, 191, 224,
    174, 176, 224, 175, 141,
];
static S_25_34: [u8; 12] = [224, 174, 169, 224, 174, 191, 224, 174, 176, 224, 175, 141];
static S_25_35: [u8; 9] = [224, 174, 169, 224, 174, 179, 224, 175, 141];
static S_25_36: [u8; 9] = [224, 174, 170, 224, 174, 179, 224, 175, 141];
static S_25_37: [u8; 9] = [224, 174, 181, 224, 174, 179, 224, 175, 141];
static S_25_38: [u8; 9] = [224, 174, 190, 224, 174, 179, 224, 175, 141];
static S_25_39: [u8; 12] = [224, 174, 169, 224, 174, 190, 224, 174, 179, 224, 175, 141];
static S_25_40: [u8; 3] = [224, 174, 149];
static S_25_41: [u8; 3] = [224, 174, 164];
static S_25_42: [u8; 3] = [224, 174, 169];
static S_25_43: [u8; 3] = [224, 174, 170];
static S_25_44: [u8; 3] = [224, 174, 175];
static S_25_45: [u8; 3] = [224, 174, 190];
static S_26_0: [u8; 18] = [
    224, 174, 149, 224, 174, 191, 224, 174, 169, 224, 175, 141, 224, 174, 177, 224, 175, 141,
];
static S_26_1: [u8; 21] = [
    224, 174, 190, 224, 174, 168, 224, 174, 191, 224, 174, 169, 224, 175, 141, 224, 174, 177, 224,
    175, 141,
];
static S_26_2: [u8; 12] = [224, 174, 149, 224, 174, 191, 224, 174, 177, 224, 175, 141];
static S_26_3: [u8; 15] = [
    224, 174, 149, 224, 174, 191, 224, 174, 169, 224, 175, 141, 224, 174, 177,
];
static S_26_4: [u8; 18] = [
    224, 174, 190, 224, 174, 168, 224, 174, 191, 224, 174, 169, 224, 175, 141, 224, 174, 177,
];
static S_26_5: [u8; 9] = [224, 174, 149, 224, 174, 191, 224, 174, 177];
static A_0: [Among; 4] = [
    Among {
        s: &S_0_0,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_0_2,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_1: [Among; 10] = [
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
        substring_i: 0,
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
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_8,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_9,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_2: [Among; 3] = [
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
];
static A_3: [Among; 8] = [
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
    Among {
        s: &S_3_4,
        substring_i: 0,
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
];
static A_4: [Among; 3] = [
    Among {
        s: &[],
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_1,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_2,
        substring_i: -2,
        result: 1,
        function: 0,
    },
];
static A_5: [Among; 17] = [
    Among {
        s: &S_5_0,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_5_1,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_5_2,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_5_3,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_5_4,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_5_5,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_5_6,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_5_7,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_5_8,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_10,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_5_11,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_12,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_5_13,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_14,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_15,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_16,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_6: [Among; 6] = [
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
    Among {
        s: &S_6_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_7: [Among; 6] = [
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
    Among {
        s: &S_7_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_7_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_7_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_7_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_8: [Among; 11] = [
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
    Among {
        s: &S_8_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_8_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_8_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_8_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_8_8,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_8_9,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_8_10,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_9: [Among; 9] = [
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
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_8,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_10: [Among; 3] = [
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
    Among {
        s: &S_10_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_11: [Among; 10] = [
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
    Among {
        s: &S_11_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_11_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_11_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_11_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_11_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_11_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_11_8,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_11_9,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_12: [Among; 6] = [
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
    Among {
        s: &S_12_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_12_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_13: [Among; 4] = [
    Among {
        s: &S_13_0,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_13_1,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_13_2,
        substring_i: -2,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_13_3,
        substring_i: -3,
        result: 2,
        function: 0,
    },
];
static A_14: [Among; 3] = [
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
];
static A_15: [Among; 2] = [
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
];
static A_16: [Among; 8] = [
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
    Among {
        s: &S_16_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_16_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_16_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_16_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_16_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_16_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_17: [Among; 26] = [
    Among {
        s: &S_17_0,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_17_1,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_17_2,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_17_3,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_17_4,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_17_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_17_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_17_7,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_17_8,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_17_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_17_10,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_17_11,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_17_12,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_17_13,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_17_14,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_17_15,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_17_16,
        substring_i: -1,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_17_17,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_17_18,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_17_19,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_17_20,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_17_21,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_17_22,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_17_23,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_17_24,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_17_25,
        substring_i: 0,
        result: 3,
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
static A_19: [Among; 8] = [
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
    Among {
        s: &S_19_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_19_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_19_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_19_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_19_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_19_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_20: [Among; 22] = [
    Among {
        s: &S_20_0,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_20_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_20_2,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_20_3,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_20_4,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_20_5,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_20_6,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_20_7,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_20_8,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_20_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_20_10,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_20_11,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_20_12,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_20_13,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_20_14,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_20_15,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_20_16,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_20_17,
        substring_i: -3,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_20_18,
        substring_i: -4,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_20_19,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_20_20,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_20_21,
        substring_i: 0,
        result: 2,
        function: 0,
    },
];
static A_21: [Among; 6] = [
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
];
static A_22: [Among; 6] = [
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
    Among {
        s: &S_22_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_22_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_23: [Among; 12] = [
    Among {
        s: &S_23_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_23_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_23_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_23_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_23_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_23_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_23_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_23_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_23_8,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_23_9,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_23_10,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_23_11,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_24: [Among; 8] = [
    Among {
        s: &S_24_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_24_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_24_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_24_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_24_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_24_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_24_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_24_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_25: [Among; 46] = [
    Among {
        s: &S_25_0,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_25_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_2,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_25_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_4,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_7,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_25_8,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_10,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_25_11,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_25_12,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_13,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_14,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_15,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_25_16,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_17,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_18,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_25_19,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_25_20,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_25_21,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_22,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_23,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_25_24,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_25_25,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_25_26,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_27,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_28,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_25_29,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_30,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_25_31,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_32,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_33,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_34,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_25_35,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_36,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_37,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_38,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_25_39,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_40,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_41,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_42,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_43,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_44,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_25_45,
        substring_i: 0,
        result: 5,
        function: 0,
    },
];
static A_26: [Among; 6] = [
    Among {
        s: &S_26_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_26_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_26_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_26_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_26_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_26_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];

fn r_has_min_length(z: &mut Z) -> i32 {
    return ((len_utf8(&z.p) > 4) as i32);
}

fn r_fix_va_start(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.bra = z.c;
    if ((((z.c + 5) >= z.l) || (((z.p[(z.c + 5) as usize] as i32) >> 5) != 4))
        || !(((3078 >> ((z.p[(z.c + 5) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among(z, &A_0, None);
    if !(among_var != 0) {
        return 0;
    }
    z.ket = z.c;
    'l1: {
        match among_var {
            1 => {
                {
                    ret = slice_from_s(z, 3, &S_0);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 3, &S_1);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 3, &S_2);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 3, &S_3);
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

fn r_fix_endings(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        v_1 = z.c;
        'l1: loop {
            v_2 = z.c;
            'lab1: {
                {
                    ret = r_fix_ending(z);
                    if (ret == 0) {
                        break 'lab1;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                continue 'l1;
            }
            z.c = v_2;
            break 'l1;
        }
        z.c = v_1;
    }
    return 1;
}

fn r_remove_question_prefixes(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.bra = z.c;
    if !(eq_s(z, 3, &S_4) != 0) {
        return 0;
    }
    if !(find_among(z, &A_1, None) != 0) {
        return 0;
    }
    if !(eq_s(z, 3, &S_5) != 0) {
        return 0;
    }
    z.ket = z.c;
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    {
        v_1 = z.c;
        {
            ret = r_fix_va_start(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_1;
    }
    return 1;
}

fn r_fix_ending(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    if (len_utf8(&z.p) <= 3) {
        return 0;
    }
    z.lb = z.c;
    z.c = z.l;
    'l1: loop {
        v_1 = (z.l - z.c);
        z.ket = z.c;
        among_var = find_among_b(z, &A_5, None);
        'lab0: {
            if !(among_var != 0) {
                break 'lab0;
            }
            z.bra = z.c;
            'l2: {
                match among_var {
                    1 => {
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    2 => {
                        {
                            v_2 = (z.l - z.c);
                            if !(find_among_b(z, &A_2, None) != 0) {
                                break 'lab0;
                            }
                            z.c = (z.l - v_2);
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    3 => {
                        {
                            ret = slice_from_s(z, 6, &S_6);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    4 => {
                        {
                            ret = slice_from_s(z, 6, &S_7);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    5 => {
                        {
                            ret = slice_from_s(z, 6, &S_8);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    6 => {
                        if !(z.x.b_found_vetrumai_urupu != 0) {
                            break 'lab0;
                        }
                        {
                            v_3 = (z.l - z.c);
                            'lab1: {
                                if !(eq_s_b(z, 3, &S_9) != 0) {
                                    break 'lab1;
                                }
                                break 'lab0;
                            }
                            z.c = (z.l - v_3);
                        }
                        {
                            ret = slice_from_s(z, 6, &S_10);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    7 => {
                        {
                            ret = slice_from_s(z, 3, &S_11);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    8 => {
                        {
                            v_4 = (z.l - z.c);
                            'lab2: {
                                if !(find_among_b(z, &A_3, None) != 0) {
                                    break 'lab2;
                                }
                                break 'lab0;
                            }
                            z.c = (z.l - v_4);
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    9 => {
                        if (((z.c - 2) <= z.lb)
                            || (((z.p[(z.c - 1) as usize] as i32) != 136)
                                && ((z.p[(z.c - 1) as usize] as i32) != 141)))
                        {
                            among_var = 2;
                        } else {
                            among_var = find_among_b(z, &A_4, None);
                        }
                        'l3: {
                            match among_var {
                                1 => {
                                    {
                                        ret = slice_del(z);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                2 => {
                                    {
                                        ret = slice_from_s(z, 6, &S_12);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                _ => {}
                            }
                        }
                        break 'l2;
                    }
                    _ => {}
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        z.ket = z.c;
        if !(eq_s_b(z, 3, &S_13) != 0) {
            return 0;
        }
        'l4: loop {
            v_5 = (z.l - z.c);
            'lab3: {
                if !(find_among_b(z, &A_6, None) != 0) {
                    break 'lab3;
                }
                {
                    v_6 = (z.l - z.c);
                    'lab4: {
                        if !(eq_s_b(z, 3, &S_14) != 0) {
                            z.c = (z.l - v_6);
                            break 'lab4;
                        }
                        if !(find_among_b(z, &A_7, None) != 0) {
                            z.c = (z.l - v_6);
                            break 'lab4;
                        }
                    }
                }
                z.bra = z.c;
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l4;
            }
            z.c = (z.l - v_5);
            'lab5: {
                if !(find_among_b(z, &A_8, None) != 0) {
                    break 'lab5;
                }
                z.bra = z.c;
                if !(eq_s_b(z, 3, &S_15) != 0) {
                    break 'lab5;
                }
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l4;
            }
            z.c = (z.l - v_5);
            {
                v_7 = (z.l - z.c);
                if !(find_among_b(z, &A_9, None) != 0) {
                    return 0;
                }
                z.c = (z.l - v_7);
            }
            z.bra = z.c;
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
    z.c = z.lb;
    return 1;
}

fn r_remove_pronoun_prefixes(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.bra = z.c;
    if ((((z.c + 2) >= z.l) || (((z.p[(z.c + 2) as usize] as i32) >> 5) != 4))
        || !(((672 >> ((z.p[(z.c + 2) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    if !(find_among(z, &A_10, None) != 0) {
        return 0;
    }
    if !(find_among(z, &A_11, None) != 0) {
        return 0;
    }
    if !(eq_s(z, 3, &S_16) != 0) {
        return 0;
    }
    z.ket = z.c;
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    {
        v_1 = z.c;
        {
            ret = r_fix_va_start(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_1;
    }
    return 1;
}

fn r_remove_plural_suffix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.lb = z.c;
    z.c = z.l;
    z.ket = z.c;
    if (((z.c - 8) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 141)) {
        return 0;
    }
    among_var = find_among_b(z, &A_13, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                'l2: loop {
                    v_1 = (z.l - z.c);
                    'lab0: {
                        if !(find_among_b(z, &A_12, None) != 0) {
                            break 'lab0;
                        }
                        {
                            ret = slice_from_s(z, 9, &S_17);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    {
                        ret = slice_from_s(z, 3, &S_18);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l2;
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 6, &S_19);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 6, &S_20);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            _ => {}
        }
    }
    z.c = z.lb;
    return 1;
}

fn r_remove_question_suffixes(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        ret = r_has_min_length(z);
        if (ret <= 0) {
            return ret;
        }
    }
    z.lb = z.c;
    z.c = z.l;
    {
        v_1 = (z.l - z.c);
        z.ket = z.c;
        'lab0: {
            if !(find_among_b(z, &A_14, None) != 0) {
                break 'lab0;
            }
            z.bra = z.c;
            {
                ret = slice_from_s(z, 3, &S_21);
                if (ret < 0) {
                    return ret;
                }
            }
        }
        z.c = (z.l - v_1);
    }
    z.c = z.lb;
    {
        ret = r_fix_endings(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_remove_command_suffixes(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = r_has_min_length(z);
        if (ret <= 0) {
            return ret;
        }
    }
    z.lb = z.c;
    z.c = z.l;
    z.ket = z.c;
    if (((z.c - 5) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 191)) {
        return 0;
    }
    if !(find_among_b(z, &A_15, None) != 0) {
        return 0;
    }
    z.bra = z.c;
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    z.c = z.lb;
    return 1;
}

fn r_remove_um(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        ret = r_has_min_length(z);
        if (ret <= 0) {
            return ret;
        }
    }
    z.lb = z.c;
    z.c = z.l;
    z.ket = z.c;
    if !(eq_s_b(z, 9, &S_22) != 0) {
        return 0;
    }
    z.bra = z.c;
    {
        ret = slice_from_s(z, 3, &S_23);
        if (ret < 0) {
            return ret;
        }
    }
    z.c = z.lb;
    {
        v_1 = z.c;
        {
            ret = r_fix_ending(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_1;
    }
    return 1;
}

fn r_remove_common_word_endings(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        ret = r_has_min_length(z);
        if (ret <= 0) {
            return ret;
        }
    }
    z.lb = z.c;
    z.c = z.l;
    z.ket = z.c;
    among_var = find_among_b(z, &A_17, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                {
                    ret = slice_from_s(z, 3, &S_24);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    v_1 = (z.l - z.c);
                    'lab0: {
                        if !(find_among_b(z, &A_16, None) != 0) {
                            break 'lab0;
                        }
                        return 0;
                    }
                    z.c = (z.l - v_1);
                }
                {
                    ret = slice_from_s(z, 3, &S_25);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            _ => {}
        }
    }
    z.c = z.lb;
    {
        ret = r_fix_endings(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_remove_vetrumai_urupukal(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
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
    z.x.b_found_vetrumai_urupu = 0;
    {
        ret = r_has_min_length(z);
        if (ret <= 0) {
            return ret;
        }
    }
    z.lb = z.c;
    z.c = z.l;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            {
                v_2 = (z.l - z.c);
                z.ket = z.c;
                if ((((z.c - 2) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 4))
                    || !((((-2147475197) >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
                {
                    break 'lab0;
                }
                among_var = find_among_b(z, &A_20, None);
                if !(among_var != 0) {
                    break 'lab0;
                }
                z.bra = z.c;
                'l2: {
                    match among_var {
                        1 => {
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        2 => {
                            {
                                ret = slice_from_s(z, 3, &S_26);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        3 => {
                            {
                                v_3 = (z.l - z.c);
                                'lab1: {
                                    if !(eq_s_b(z, 3, &S_27) != 0) {
                                        break 'lab1;
                                    }
                                    break 'lab0;
                                }
                                z.c = (z.l - v_3);
                            }
                            {
                                ret = slice_from_s(z, 3, &S_28);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        4 => {
                            if (len_utf8(&z.p) < 7) {
                                break 'lab0;
                            }
                            {
                                ret = slice_from_s(z, 3, &S_29);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        5 => {
                            {
                                v_4 = (z.l - z.c);
                                'lab2: {
                                    if !(find_among_b(z, &A_18, None) != 0) {
                                        break 'lab2;
                                    }
                                    break 'lab0;
                                }
                                z.c = (z.l - v_4);
                            }
                            {
                                ret = slice_from_s(z, 3, &S_30);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        6 => {
                            {
                                v_5 = (z.l - z.c);
                                'lab3: {
                                    if !(find_among_b(z, &A_19, None) != 0) {
                                        break 'lab3;
                                    }
                                    break 'lab0;
                                }
                                z.c = (z.l - v_5);
                            }
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        7 => {
                            {
                                ret = slice_from_s(z, 3, &S_31);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        _ => {}
                    }
                }
                z.c = (z.l - v_2);
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        {
            v_6 = (z.l - z.c);
            z.ket = z.c;
            if !(eq_s_b(z, 3, &S_32) != 0) {
                return 0;
            }
            'l3: loop {
                v_7 = (z.l - z.c);
                'lab4: {
                    {
                        v_8 = (z.l - z.c);
                        'lab5: {
                            if !(find_among_b(z, &A_21, None) != 0) {
                                break 'lab5;
                            }
                            break 'lab4;
                        }
                        z.c = (z.l - v_8);
                    }
                    break 'l3;
                }
                z.c = (z.l - v_7);
                {
                    v_9 = (z.l - z.c);
                    if !(find_among_b(z, &A_22, None) != 0) {
                        return 0;
                    }
                    if !(eq_s_b(z, 3, &S_33) != 0) {
                        return 0;
                    }
                    z.c = (z.l - v_9);
                }
                break 'l3;
            }
            z.bra = z.c;
            {
                ret = slice_from_s(z, 3, &S_34);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_6);
        }
        break 'l1;
    }
    z.x.b_found_vetrumai_urupu = 1;
    {
        v_10 = (z.l - z.c);
        z.ket = z.c;
        'lab6: {
            if !(eq_s_b(z, 9, &S_35) != 0) {
                break 'lab6;
            }
            z.bra = z.c;
            {
                ret = slice_from_s(z, 3, &S_36);
                if (ret < 0) {
                    return ret;
                }
            }
        }
        z.c = (z.l - v_10);
    }
    z.c = z.lb;
    {
        ret = r_fix_endings(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_remove_tense_suffixes(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    'l1: loop {
        v_1 = z.c;
        'lab0: {
            {
                ret = r_remove_tense_suffix(z);
                if (ret == 0) {
                    break 'lab0;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            continue 'l1;
        }
        z.c = v_1;
        break 'l1;
    }
    return 1;
}

fn r_remove_tense_suffix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut b_found_a_match: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    b_found_a_match = 0;
    {
        ret = r_has_min_length(z);
        if (ret <= 0) {
            return ret;
        }
    }
    z.lb = z.c;
    z.c = z.l;
    {
        v_1 = (z.l - z.c);
        'lab0: {
            {
                v_2 = (z.l - z.c);
                z.ket = z.c;
                among_var = find_among_b(z, &A_25, None);
                if !(among_var != 0) {
                    break 'lab0;
                }
                z.bra = z.c;
                'l1: {
                    match among_var {
                        1 => {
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
                                v_3 = (z.l - z.c);
                                'lab1: {
                                    if ((((z.c - 2) <= z.lb)
                                        || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 4))
                                        || !(((1951712
                                            >> ((z.p[(z.c - 1) as usize] as i32) & 31))
                                            & 1)
                                            != 0))
                                    {
                                        break 'lab1;
                                    }
                                    if !(find_among_b(z, &A_23, None) != 0) {
                                        break 'lab1;
                                    }
                                    break 'lab0;
                                }
                                z.c = (z.l - v_3);
                            }
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l1;
                        }
                        3 => {
                            {
                                v_4 = (z.l - z.c);
                                'lab2: {
                                    if !(find_among_b(z, &A_24, None) != 0) {
                                        break 'lab2;
                                    }
                                    break 'lab0;
                                }
                                z.c = (z.l - v_4);
                            }
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l1;
                        }
                        4 => {
                            {
                                v_5 = (z.l - z.c);
                                'lab3: {
                                    if !(eq_s_b(z, 3, &S_37) != 0) {
                                        break 'lab3;
                                    }
                                    break 'lab0;
                                }
                                z.c = (z.l - v_5);
                            }
                            {
                                ret = slice_from_s(z, 3, &S_38);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l1;
                        }
                        5 => {
                            {
                                ret = slice_from_s(z, 3, &S_39);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l1;
                        }
                        6 => {
                            {
                                v_6 = (z.l - z.c);
                                if !(eq_s_b(z, 3, &S_40) != 0) {
                                    break 'lab0;
                                }
                                z.c = (z.l - v_6);
                            }
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l1;
                        }
                        _ => {}
                    }
                }
                b_found_a_match = 1;
                z.c = (z.l - v_2);
            }
        }
        z.c = (z.l - v_1);
    }
    {
        v_7 = (z.l - z.c);
        z.ket = z.c;
        'lab4: {
            if (((z.c - 8) <= z.lb)
                || (((z.p[(z.c - 1) as usize] as i32) != 141)
                    && ((z.p[(z.c - 1) as usize] as i32) != 177)))
            {
                break 'lab4;
            }
            if !(find_among_b(z, &A_26, None) != 0) {
                break 'lab4;
            }
            z.bra = z.c;
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
            b_found_a_match = 1;
        }
        z.c = (z.l - v_7);
    }
    z.c = z.lb;
    {
        ret = r_fix_endings(z);
        if (ret < 0) {
            return ret;
        }
    }
    return b_found_a_match;
}

pub fn stem(z: &mut Z) -> i32 {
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
    z.x.b_found_vetrumai_urupu = 0;
    {
        v_1 = z.c;
        {
            ret = r_fix_ending(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_1;
    }
    {
        ret = r_has_min_length(z);
        if (ret <= 0) {
            return ret;
        }
    }
    {
        v_2 = z.c;
        {
            ret = r_remove_question_prefixes(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_2;
    }
    {
        v_3 = z.c;
        {
            ret = r_remove_pronoun_prefixes(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_3;
    }
    {
        v_4 = z.c;
        {
            ret = r_remove_question_suffixes(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_4;
    }
    {
        v_5 = z.c;
        {
            ret = r_remove_um(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_5;
    }
    {
        v_6 = z.c;
        {
            ret = r_remove_common_word_endings(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_6;
    }
    {
        v_7 = z.c;
        {
            ret = r_remove_vetrumai_urupukal(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_7;
    }
    {
        v_8 = z.c;
        {
            ret = r_remove_plural_suffix(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_8;
    }
    {
        v_9 = z.c;
        {
            ret = r_remove_command_suffixes(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_9;
    }
    {
        v_10 = z.c;
        {
            ret = r_remove_tense_suffixes(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_10;
    }
    return 1;
}
