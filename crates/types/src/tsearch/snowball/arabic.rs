//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_arabic.c`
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
    pub b_is_defined: i32,
    pub b_is_verb: i32,
    pub b_is_noun: i32,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 1] = [48];
static S_1: [u8; 1] = [49];
static S_2: [u8; 1] = [50];
static S_3: [u8; 1] = [51];
static S_4: [u8; 1] = [52];
static S_5: [u8; 1] = [53];
static S_6: [u8; 1] = [54];
static S_7: [u8; 1] = [55];
static S_8: [u8; 1] = [56];
static S_9: [u8; 1] = [57];
static S_10: [u8; 2] = [216, 161];
static S_11: [u8; 2] = [216, 163];
static S_12: [u8; 2] = [216, 165];
static S_13: [u8; 2] = [216, 166];
static S_14: [u8; 2] = [216, 162];
static S_15: [u8; 2] = [216, 164];
static S_16: [u8; 2] = [216, 167];
static S_17: [u8; 2] = [216, 168];
static S_18: [u8; 2] = [216, 169];
static S_19: [u8; 2] = [216, 170];
static S_20: [u8; 2] = [216, 171];
static S_21: [u8; 2] = [216, 172];
static S_22: [u8; 2] = [216, 173];
static S_23: [u8; 2] = [216, 174];
static S_24: [u8; 2] = [216, 175];
static S_25: [u8; 2] = [216, 176];
static S_26: [u8; 2] = [216, 177];
static S_27: [u8; 2] = [216, 178];
static S_28: [u8; 2] = [216, 179];
static S_29: [u8; 2] = [216, 180];
static S_30: [u8; 2] = [216, 181];
static S_31: [u8; 2] = [216, 182];
static S_32: [u8; 2] = [216, 183];
static S_33: [u8; 2] = [216, 184];
static S_34: [u8; 2] = [216, 185];
static S_35: [u8; 2] = [216, 186];
static S_36: [u8; 2] = [217, 129];
static S_37: [u8; 2] = [217, 130];
static S_38: [u8; 2] = [217, 131];
static S_39: [u8; 2] = [217, 132];
static S_40: [u8; 2] = [217, 133];
static S_41: [u8; 2] = [217, 134];
static S_42: [u8; 2] = [217, 135];
static S_43: [u8; 2] = [217, 136];
static S_44: [u8; 2] = [217, 137];
static S_45: [u8; 2] = [217, 138];
static S_46: [u8; 4] = [217, 132, 216, 167];
static S_47: [u8; 4] = [217, 132, 216, 163];
static S_48: [u8; 4] = [217, 132, 216, 165];
static S_49: [u8; 4] = [217, 132, 216, 162];
static S_50: [u8; 2] = [216, 161];
static S_51: [u8; 2] = [216, 167];
static S_52: [u8; 2] = [217, 136];
static S_53: [u8; 2] = [217, 138];
static S_54: [u8; 2] = [216, 163];
static S_55: [u8; 2] = [216, 162];
static S_56: [u8; 2] = [216, 167];
static S_57: [u8; 2] = [216, 165];
static S_58: [u8; 2] = [216, 167];
static S_59: [u8; 2] = [216, 168];
static S_60: [u8; 2] = [217, 131];
static S_61: [u8; 2] = [217, 138];
static S_62: [u8; 2] = [216, 170];
static S_63: [u8; 2] = [217, 134];
static S_64: [u8; 2] = [216, 163];
static S_65: [u8; 6] = [216, 167, 216, 179, 216, 170];
static S_66: [u8; 2] = [217, 134];
static S_67: [u8; 4] = [216, 167, 216, 170];
static S_68: [u8; 2] = [216, 170];
static S_69: [u8; 2] = [216, 169];
static S_70: [u8; 2] = [217, 138];
static S_71: [u8; 2] = [217, 137];
static S_72: [u8; 2] = [217, 138];
static S_0_0: [u8; 2] = [217, 128];
static S_0_1: [u8; 2] = [217, 139];
static S_0_2: [u8; 2] = [217, 140];
static S_0_3: [u8; 2] = [217, 141];
static S_0_4: [u8; 2] = [217, 142];
static S_0_5: [u8; 2] = [217, 143];
static S_0_6: [u8; 2] = [217, 144];
static S_0_7: [u8; 2] = [217, 145];
static S_0_8: [u8; 2] = [217, 146];
static S_0_9: [u8; 2] = [217, 160];
static S_0_10: [u8; 2] = [217, 161];
static S_0_11: [u8; 2] = [217, 162];
static S_0_12: [u8; 2] = [217, 163];
static S_0_13: [u8; 2] = [217, 164];
static S_0_14: [u8; 2] = [217, 165];
static S_0_15: [u8; 2] = [217, 166];
static S_0_16: [u8; 2] = [217, 167];
static S_0_17: [u8; 2] = [217, 168];
static S_0_18: [u8; 2] = [217, 169];
static S_0_19: [u8; 3] = [239, 186, 128];
static S_0_20: [u8; 3] = [239, 186, 129];
static S_0_21: [u8; 3] = [239, 186, 130];
static S_0_22: [u8; 3] = [239, 186, 131];
static S_0_23: [u8; 3] = [239, 186, 132];
static S_0_24: [u8; 3] = [239, 186, 133];
static S_0_25: [u8; 3] = [239, 186, 134];
static S_0_26: [u8; 3] = [239, 186, 135];
static S_0_27: [u8; 3] = [239, 186, 136];
static S_0_28: [u8; 3] = [239, 186, 137];
static S_0_29: [u8; 3] = [239, 186, 138];
static S_0_30: [u8; 3] = [239, 186, 139];
static S_0_31: [u8; 3] = [239, 186, 140];
static S_0_32: [u8; 3] = [239, 186, 141];
static S_0_33: [u8; 3] = [239, 186, 142];
static S_0_34: [u8; 3] = [239, 186, 143];
static S_0_35: [u8; 3] = [239, 186, 144];
static S_0_36: [u8; 3] = [239, 186, 145];
static S_0_37: [u8; 3] = [239, 186, 146];
static S_0_38: [u8; 3] = [239, 186, 147];
static S_0_39: [u8; 3] = [239, 186, 148];
static S_0_40: [u8; 3] = [239, 186, 149];
static S_0_41: [u8; 3] = [239, 186, 150];
static S_0_42: [u8; 3] = [239, 186, 151];
static S_0_43: [u8; 3] = [239, 186, 152];
static S_0_44: [u8; 3] = [239, 186, 153];
static S_0_45: [u8; 3] = [239, 186, 154];
static S_0_46: [u8; 3] = [239, 186, 155];
static S_0_47: [u8; 3] = [239, 186, 156];
static S_0_48: [u8; 3] = [239, 186, 157];
static S_0_49: [u8; 3] = [239, 186, 158];
static S_0_50: [u8; 3] = [239, 186, 159];
static S_0_51: [u8; 3] = [239, 186, 160];
static S_0_52: [u8; 3] = [239, 186, 161];
static S_0_53: [u8; 3] = [239, 186, 162];
static S_0_54: [u8; 3] = [239, 186, 163];
static S_0_55: [u8; 3] = [239, 186, 164];
static S_0_56: [u8; 3] = [239, 186, 165];
static S_0_57: [u8; 3] = [239, 186, 166];
static S_0_58: [u8; 3] = [239, 186, 167];
static S_0_59: [u8; 3] = [239, 186, 168];
static S_0_60: [u8; 3] = [239, 186, 169];
static S_0_61: [u8; 3] = [239, 186, 170];
static S_0_62: [u8; 3] = [239, 186, 171];
static S_0_63: [u8; 3] = [239, 186, 172];
static S_0_64: [u8; 3] = [239, 186, 173];
static S_0_65: [u8; 3] = [239, 186, 174];
static S_0_66: [u8; 3] = [239, 186, 175];
static S_0_67: [u8; 3] = [239, 186, 176];
static S_0_68: [u8; 3] = [239, 186, 177];
static S_0_69: [u8; 3] = [239, 186, 178];
static S_0_70: [u8; 3] = [239, 186, 179];
static S_0_71: [u8; 3] = [239, 186, 180];
static S_0_72: [u8; 3] = [239, 186, 181];
static S_0_73: [u8; 3] = [239, 186, 182];
static S_0_74: [u8; 3] = [239, 186, 183];
static S_0_75: [u8; 3] = [239, 186, 184];
static S_0_76: [u8; 3] = [239, 186, 185];
static S_0_77: [u8; 3] = [239, 186, 186];
static S_0_78: [u8; 3] = [239, 186, 187];
static S_0_79: [u8; 3] = [239, 186, 188];
static S_0_80: [u8; 3] = [239, 186, 189];
static S_0_81: [u8; 3] = [239, 186, 190];
static S_0_82: [u8; 3] = [239, 186, 191];
static S_0_83: [u8; 3] = [239, 187, 128];
static S_0_84: [u8; 3] = [239, 187, 129];
static S_0_85: [u8; 3] = [239, 187, 130];
static S_0_86: [u8; 3] = [239, 187, 131];
static S_0_87: [u8; 3] = [239, 187, 132];
static S_0_88: [u8; 3] = [239, 187, 133];
static S_0_89: [u8; 3] = [239, 187, 134];
static S_0_90: [u8; 3] = [239, 187, 135];
static S_0_91: [u8; 3] = [239, 187, 136];
static S_0_92: [u8; 3] = [239, 187, 137];
static S_0_93: [u8; 3] = [239, 187, 138];
static S_0_94: [u8; 3] = [239, 187, 139];
static S_0_95: [u8; 3] = [239, 187, 140];
static S_0_96: [u8; 3] = [239, 187, 141];
static S_0_97: [u8; 3] = [239, 187, 142];
static S_0_98: [u8; 3] = [239, 187, 143];
static S_0_99: [u8; 3] = [239, 187, 144];
static S_0_100: [u8; 3] = [239, 187, 145];
static S_0_101: [u8; 3] = [239, 187, 146];
static S_0_102: [u8; 3] = [239, 187, 147];
static S_0_103: [u8; 3] = [239, 187, 148];
static S_0_104: [u8; 3] = [239, 187, 149];
static S_0_105: [u8; 3] = [239, 187, 150];
static S_0_106: [u8; 3] = [239, 187, 151];
static S_0_107: [u8; 3] = [239, 187, 152];
static S_0_108: [u8; 3] = [239, 187, 153];
static S_0_109: [u8; 3] = [239, 187, 154];
static S_0_110: [u8; 3] = [239, 187, 155];
static S_0_111: [u8; 3] = [239, 187, 156];
static S_0_112: [u8; 3] = [239, 187, 157];
static S_0_113: [u8; 3] = [239, 187, 158];
static S_0_114: [u8; 3] = [239, 187, 159];
static S_0_115: [u8; 3] = [239, 187, 160];
static S_0_116: [u8; 3] = [239, 187, 161];
static S_0_117: [u8; 3] = [239, 187, 162];
static S_0_118: [u8; 3] = [239, 187, 163];
static S_0_119: [u8; 3] = [239, 187, 164];
static S_0_120: [u8; 3] = [239, 187, 165];
static S_0_121: [u8; 3] = [239, 187, 166];
static S_0_122: [u8; 3] = [239, 187, 167];
static S_0_123: [u8; 3] = [239, 187, 168];
static S_0_124: [u8; 3] = [239, 187, 169];
static S_0_125: [u8; 3] = [239, 187, 170];
static S_0_126: [u8; 3] = [239, 187, 171];
static S_0_127: [u8; 3] = [239, 187, 172];
static S_0_128: [u8; 3] = [239, 187, 173];
static S_0_129: [u8; 3] = [239, 187, 174];
static S_0_130: [u8; 3] = [239, 187, 175];
static S_0_131: [u8; 3] = [239, 187, 176];
static S_0_132: [u8; 3] = [239, 187, 177];
static S_0_133: [u8; 3] = [239, 187, 178];
static S_0_134: [u8; 3] = [239, 187, 179];
static S_0_135: [u8; 3] = [239, 187, 180];
static S_0_136: [u8; 3] = [239, 187, 181];
static S_0_137: [u8; 3] = [239, 187, 182];
static S_0_138: [u8; 3] = [239, 187, 183];
static S_0_139: [u8; 3] = [239, 187, 184];
static S_0_140: [u8; 3] = [239, 187, 185];
static S_0_141: [u8; 3] = [239, 187, 186];
static S_0_142: [u8; 3] = [239, 187, 187];
static S_0_143: [u8; 3] = [239, 187, 188];
static S_1_0: [u8; 2] = [216, 162];
static S_1_1: [u8; 2] = [216, 163];
static S_1_2: [u8; 2] = [216, 164];
static S_1_3: [u8; 2] = [216, 165];
static S_1_4: [u8; 2] = [216, 166];
static S_2_0: [u8; 2] = [216, 162];
static S_2_1: [u8; 2] = [216, 163];
static S_2_2: [u8; 2] = [216, 164];
static S_2_3: [u8; 2] = [216, 165];
static S_2_4: [u8; 2] = [216, 166];
static S_3_0: [u8; 4] = [216, 167, 217, 132];
static S_3_1: [u8; 6] = [216, 168, 216, 167, 217, 132];
static S_3_2: [u8; 6] = [217, 131, 216, 167, 217, 132];
static S_3_3: [u8; 4] = [217, 132, 217, 132];
static S_4_0: [u8; 4] = [216, 163, 216, 162];
static S_4_1: [u8; 4] = [216, 163, 216, 163];
static S_4_2: [u8; 4] = [216, 163, 216, 164];
static S_4_3: [u8; 4] = [216, 163, 216, 165];
static S_4_4: [u8; 4] = [216, 163, 216, 167];
static S_5_0: [u8; 2] = [217, 129];
static S_5_1: [u8; 2] = [217, 136];
static S_6_0: [u8; 4] = [216, 167, 217, 132];
static S_6_1: [u8; 6] = [216, 168, 216, 167, 217, 132];
static S_6_2: [u8; 6] = [217, 131, 216, 167, 217, 132];
static S_6_3: [u8; 4] = [217, 132, 217, 132];
static S_7_0: [u8; 2] = [216, 168];
static S_7_1: [u8; 4] = [216, 168, 216, 167];
static S_7_2: [u8; 4] = [216, 168, 216, 168];
static S_7_3: [u8; 4] = [217, 131, 217, 131];
static S_8_0: [u8; 4] = [216, 179, 216, 163];
static S_8_1: [u8; 4] = [216, 179, 216, 170];
static S_8_2: [u8; 4] = [216, 179, 217, 134];
static S_8_3: [u8; 4] = [216, 179, 217, 138];
static S_9_0: [u8; 6] = [216, 170, 216, 179, 216, 170];
static S_9_1: [u8; 6] = [217, 134, 216, 179, 216, 170];
static S_9_2: [u8; 6] = [217, 138, 216, 179, 216, 170];
static S_10_0: [u8; 2] = [217, 131];
static S_10_1: [u8; 4] = [217, 131, 217, 133];
static S_10_2: [u8; 4] = [217, 135, 217, 133];
static S_10_3: [u8; 4] = [217, 135, 217, 134];
static S_10_4: [u8; 2] = [217, 135];
static S_10_5: [u8; 2] = [217, 138];
static S_10_6: [u8; 6] = [217, 131, 217, 133, 216, 167];
static S_10_7: [u8; 6] = [217, 135, 217, 133, 216, 167];
static S_10_8: [u8; 4] = [217, 134, 216, 167];
static S_10_9: [u8; 4] = [217, 135, 216, 167];
static S_11_0: [u8; 2] = [217, 136];
static S_11_1: [u8; 2] = [217, 138];
static S_11_2: [u8; 2] = [216, 167];
static S_12_0: [u8; 2] = [217, 131];
static S_12_1: [u8; 4] = [217, 131, 217, 133];
static S_12_2: [u8; 4] = [217, 135, 217, 133];
static S_12_3: [u8; 4] = [217, 131, 217, 134];
static S_12_4: [u8; 4] = [217, 135, 217, 134];
static S_12_5: [u8; 2] = [217, 135];
static S_12_6: [u8; 6] = [217, 131, 217, 133, 217, 136];
static S_12_7: [u8; 4] = [217, 134, 217, 138];
static S_12_8: [u8; 6] = [217, 131, 217, 133, 216, 167];
static S_12_9: [u8; 6] = [217, 135, 217, 133, 216, 167];
static S_12_10: [u8; 4] = [217, 134, 216, 167];
static S_12_11: [u8; 4] = [217, 135, 216, 167];
static S_13_0: [u8; 2] = [217, 134];
static S_13_1: [u8; 4] = [217, 136, 217, 134];
static S_13_2: [u8; 4] = [217, 138, 217, 134];
static S_13_3: [u8; 4] = [216, 167, 217, 134];
static S_13_4: [u8; 4] = [216, 170, 217, 134];
static S_13_5: [u8; 2] = [217, 138];
static S_13_6: [u8; 2] = [216, 167];
static S_13_7: [u8; 6] = [216, 170, 217, 133, 216, 167];
static S_13_8: [u8; 4] = [217, 134, 216, 167];
static S_13_9: [u8; 4] = [216, 170, 216, 167];
static S_13_10: [u8; 2] = [216, 170];
static S_14_0: [u8; 4] = [216, 170, 217, 133];
static S_14_1: [u8; 4] = [217, 136, 216, 167];
static S_15_0: [u8; 2] = [217, 136];
static S_15_1: [u8; 6] = [216, 170, 217, 133, 217, 136];
static A_0: [Among; 144] = [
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
        substring_i: 0,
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
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_10,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_0_11,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_0_12,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_0_13,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_0_14,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_0_15,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_0_16,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_0_17,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_0_18,
        substring_i: 0,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_0_19,
        substring_i: 0,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_0_20,
        substring_i: 0,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_0_21,
        substring_i: 0,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_0_22,
        substring_i: 0,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_0_23,
        substring_i: 0,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_0_24,
        substring_i: 0,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_0_25,
        substring_i: 0,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_0_26,
        substring_i: 0,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_0_27,
        substring_i: 0,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_0_28,
        substring_i: 0,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_0_29,
        substring_i: 0,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_0_30,
        substring_i: 0,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_0_31,
        substring_i: 0,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_0_32,
        substring_i: 0,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_0_33,
        substring_i: 0,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_0_34,
        substring_i: 0,
        result: 19,
        function: 0,
    },
    Among {
        s: &S_0_35,
        substring_i: 0,
        result: 19,
        function: 0,
    },
    Among {
        s: &S_0_36,
        substring_i: 0,
        result: 19,
        function: 0,
    },
    Among {
        s: &S_0_37,
        substring_i: 0,
        result: 19,
        function: 0,
    },
    Among {
        s: &S_0_38,
        substring_i: 0,
        result: 20,
        function: 0,
    },
    Among {
        s: &S_0_39,
        substring_i: 0,
        result: 20,
        function: 0,
    },
    Among {
        s: &S_0_40,
        substring_i: 0,
        result: 21,
        function: 0,
    },
    Among {
        s: &S_0_41,
        substring_i: 0,
        result: 21,
        function: 0,
    },
    Among {
        s: &S_0_42,
        substring_i: 0,
        result: 21,
        function: 0,
    },
    Among {
        s: &S_0_43,
        substring_i: 0,
        result: 21,
        function: 0,
    },
    Among {
        s: &S_0_44,
        substring_i: 0,
        result: 22,
        function: 0,
    },
    Among {
        s: &S_0_45,
        substring_i: 0,
        result: 22,
        function: 0,
    },
    Among {
        s: &S_0_46,
        substring_i: 0,
        result: 22,
        function: 0,
    },
    Among {
        s: &S_0_47,
        substring_i: 0,
        result: 22,
        function: 0,
    },
    Among {
        s: &S_0_48,
        substring_i: 0,
        result: 23,
        function: 0,
    },
    Among {
        s: &S_0_49,
        substring_i: 0,
        result: 23,
        function: 0,
    },
    Among {
        s: &S_0_50,
        substring_i: 0,
        result: 23,
        function: 0,
    },
    Among {
        s: &S_0_51,
        substring_i: 0,
        result: 23,
        function: 0,
    },
    Among {
        s: &S_0_52,
        substring_i: 0,
        result: 24,
        function: 0,
    },
    Among {
        s: &S_0_53,
        substring_i: 0,
        result: 24,
        function: 0,
    },
    Among {
        s: &S_0_54,
        substring_i: 0,
        result: 24,
        function: 0,
    },
    Among {
        s: &S_0_55,
        substring_i: 0,
        result: 24,
        function: 0,
    },
    Among {
        s: &S_0_56,
        substring_i: 0,
        result: 25,
        function: 0,
    },
    Among {
        s: &S_0_57,
        substring_i: 0,
        result: 25,
        function: 0,
    },
    Among {
        s: &S_0_58,
        substring_i: 0,
        result: 25,
        function: 0,
    },
    Among {
        s: &S_0_59,
        substring_i: 0,
        result: 25,
        function: 0,
    },
    Among {
        s: &S_0_60,
        substring_i: 0,
        result: 26,
        function: 0,
    },
    Among {
        s: &S_0_61,
        substring_i: 0,
        result: 26,
        function: 0,
    },
    Among {
        s: &S_0_62,
        substring_i: 0,
        result: 27,
        function: 0,
    },
    Among {
        s: &S_0_63,
        substring_i: 0,
        result: 27,
        function: 0,
    },
    Among {
        s: &S_0_64,
        substring_i: 0,
        result: 28,
        function: 0,
    },
    Among {
        s: &S_0_65,
        substring_i: 0,
        result: 28,
        function: 0,
    },
    Among {
        s: &S_0_66,
        substring_i: 0,
        result: 29,
        function: 0,
    },
    Among {
        s: &S_0_67,
        substring_i: 0,
        result: 29,
        function: 0,
    },
    Among {
        s: &S_0_68,
        substring_i: 0,
        result: 30,
        function: 0,
    },
    Among {
        s: &S_0_69,
        substring_i: 0,
        result: 30,
        function: 0,
    },
    Among {
        s: &S_0_70,
        substring_i: 0,
        result: 30,
        function: 0,
    },
    Among {
        s: &S_0_71,
        substring_i: 0,
        result: 30,
        function: 0,
    },
    Among {
        s: &S_0_72,
        substring_i: 0,
        result: 31,
        function: 0,
    },
    Among {
        s: &S_0_73,
        substring_i: 0,
        result: 31,
        function: 0,
    },
    Among {
        s: &S_0_74,
        substring_i: 0,
        result: 31,
        function: 0,
    },
    Among {
        s: &S_0_75,
        substring_i: 0,
        result: 31,
        function: 0,
    },
    Among {
        s: &S_0_76,
        substring_i: 0,
        result: 32,
        function: 0,
    },
    Among {
        s: &S_0_77,
        substring_i: 0,
        result: 32,
        function: 0,
    },
    Among {
        s: &S_0_78,
        substring_i: 0,
        result: 32,
        function: 0,
    },
    Among {
        s: &S_0_79,
        substring_i: 0,
        result: 32,
        function: 0,
    },
    Among {
        s: &S_0_80,
        substring_i: 0,
        result: 33,
        function: 0,
    },
    Among {
        s: &S_0_81,
        substring_i: 0,
        result: 33,
        function: 0,
    },
    Among {
        s: &S_0_82,
        substring_i: 0,
        result: 33,
        function: 0,
    },
    Among {
        s: &S_0_83,
        substring_i: 0,
        result: 33,
        function: 0,
    },
    Among {
        s: &S_0_84,
        substring_i: 0,
        result: 34,
        function: 0,
    },
    Among {
        s: &S_0_85,
        substring_i: 0,
        result: 34,
        function: 0,
    },
    Among {
        s: &S_0_86,
        substring_i: 0,
        result: 34,
        function: 0,
    },
    Among {
        s: &S_0_87,
        substring_i: 0,
        result: 34,
        function: 0,
    },
    Among {
        s: &S_0_88,
        substring_i: 0,
        result: 35,
        function: 0,
    },
    Among {
        s: &S_0_89,
        substring_i: 0,
        result: 35,
        function: 0,
    },
    Among {
        s: &S_0_90,
        substring_i: 0,
        result: 35,
        function: 0,
    },
    Among {
        s: &S_0_91,
        substring_i: 0,
        result: 35,
        function: 0,
    },
    Among {
        s: &S_0_92,
        substring_i: 0,
        result: 36,
        function: 0,
    },
    Among {
        s: &S_0_93,
        substring_i: 0,
        result: 36,
        function: 0,
    },
    Among {
        s: &S_0_94,
        substring_i: 0,
        result: 36,
        function: 0,
    },
    Among {
        s: &S_0_95,
        substring_i: 0,
        result: 36,
        function: 0,
    },
    Among {
        s: &S_0_96,
        substring_i: 0,
        result: 37,
        function: 0,
    },
    Among {
        s: &S_0_97,
        substring_i: 0,
        result: 37,
        function: 0,
    },
    Among {
        s: &S_0_98,
        substring_i: 0,
        result: 37,
        function: 0,
    },
    Among {
        s: &S_0_99,
        substring_i: 0,
        result: 37,
        function: 0,
    },
    Among {
        s: &S_0_100,
        substring_i: 0,
        result: 38,
        function: 0,
    },
    Among {
        s: &S_0_101,
        substring_i: 0,
        result: 38,
        function: 0,
    },
    Among {
        s: &S_0_102,
        substring_i: 0,
        result: 38,
        function: 0,
    },
    Among {
        s: &S_0_103,
        substring_i: 0,
        result: 38,
        function: 0,
    },
    Among {
        s: &S_0_104,
        substring_i: 0,
        result: 39,
        function: 0,
    },
    Among {
        s: &S_0_105,
        substring_i: 0,
        result: 39,
        function: 0,
    },
    Among {
        s: &S_0_106,
        substring_i: 0,
        result: 39,
        function: 0,
    },
    Among {
        s: &S_0_107,
        substring_i: 0,
        result: 39,
        function: 0,
    },
    Among {
        s: &S_0_108,
        substring_i: 0,
        result: 40,
        function: 0,
    },
    Among {
        s: &S_0_109,
        substring_i: 0,
        result: 40,
        function: 0,
    },
    Among {
        s: &S_0_110,
        substring_i: 0,
        result: 40,
        function: 0,
    },
    Among {
        s: &S_0_111,
        substring_i: 0,
        result: 40,
        function: 0,
    },
    Among {
        s: &S_0_112,
        substring_i: 0,
        result: 41,
        function: 0,
    },
    Among {
        s: &S_0_113,
        substring_i: 0,
        result: 41,
        function: 0,
    },
    Among {
        s: &S_0_114,
        substring_i: 0,
        result: 41,
        function: 0,
    },
    Among {
        s: &S_0_115,
        substring_i: 0,
        result: 41,
        function: 0,
    },
    Among {
        s: &S_0_116,
        substring_i: 0,
        result: 42,
        function: 0,
    },
    Among {
        s: &S_0_117,
        substring_i: 0,
        result: 42,
        function: 0,
    },
    Among {
        s: &S_0_118,
        substring_i: 0,
        result: 42,
        function: 0,
    },
    Among {
        s: &S_0_119,
        substring_i: 0,
        result: 42,
        function: 0,
    },
    Among {
        s: &S_0_120,
        substring_i: 0,
        result: 43,
        function: 0,
    },
    Among {
        s: &S_0_121,
        substring_i: 0,
        result: 43,
        function: 0,
    },
    Among {
        s: &S_0_122,
        substring_i: 0,
        result: 43,
        function: 0,
    },
    Among {
        s: &S_0_123,
        substring_i: 0,
        result: 43,
        function: 0,
    },
    Among {
        s: &S_0_124,
        substring_i: 0,
        result: 44,
        function: 0,
    },
    Among {
        s: &S_0_125,
        substring_i: 0,
        result: 44,
        function: 0,
    },
    Among {
        s: &S_0_126,
        substring_i: 0,
        result: 44,
        function: 0,
    },
    Among {
        s: &S_0_127,
        substring_i: 0,
        result: 44,
        function: 0,
    },
    Among {
        s: &S_0_128,
        substring_i: 0,
        result: 45,
        function: 0,
    },
    Among {
        s: &S_0_129,
        substring_i: 0,
        result: 45,
        function: 0,
    },
    Among {
        s: &S_0_130,
        substring_i: 0,
        result: 46,
        function: 0,
    },
    Among {
        s: &S_0_131,
        substring_i: 0,
        result: 46,
        function: 0,
    },
    Among {
        s: &S_0_132,
        substring_i: 0,
        result: 47,
        function: 0,
    },
    Among {
        s: &S_0_133,
        substring_i: 0,
        result: 47,
        function: 0,
    },
    Among {
        s: &S_0_134,
        substring_i: 0,
        result: 47,
        function: 0,
    },
    Among {
        s: &S_0_135,
        substring_i: 0,
        result: 47,
        function: 0,
    },
    Among {
        s: &S_0_136,
        substring_i: 0,
        result: 51,
        function: 0,
    },
    Among {
        s: &S_0_137,
        substring_i: 0,
        result: 51,
        function: 0,
    },
    Among {
        s: &S_0_138,
        substring_i: 0,
        result: 49,
        function: 0,
    },
    Among {
        s: &S_0_139,
        substring_i: 0,
        result: 49,
        function: 0,
    },
    Among {
        s: &S_0_140,
        substring_i: 0,
        result: 50,
        function: 0,
    },
    Among {
        s: &S_0_141,
        substring_i: 0,
        result: 50,
        function: 0,
    },
    Among {
        s: &S_0_142,
        substring_i: 0,
        result: 48,
        function: 0,
    },
    Among {
        s: &S_0_143,
        substring_i: 0,
        result: 48,
        function: 0,
    },
];
static A_1: [Among; 5] = [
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
];
static A_2: [Among; 5] = [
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
        substring_i: 0,
        result: 2,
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
        result: 3,
        function: 0,
    },
];
static A_3: [Among; 4] = [
    Among {
        s: &S_3_0,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_3_1,
        substring_i: 0,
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
        substring_i: 0,
        result: 2,
        function: 0,
    },
];
static A_4: [Among; 5] = [
    Among {
        s: &S_4_0,
        substring_i: 0,
        result: 2,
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
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_4_4,
        substring_i: 0,
        result: 3,
        function: 0,
    },
];
static A_5: [Among; 2] = [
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
];
static A_6: [Among; 4] = [
    Among {
        s: &S_6_0,
        substring_i: 0,
        result: 2,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_3,
        substring_i: 0,
        result: 2,
        function: 0,
    },
];
static A_7: [Among; 4] = [
    Among {
        s: &S_7_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_1,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_7_2,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_3,
        substring_i: 0,
        result: 3,
        function: 0,
    },
];
static A_8: [Among; 4] = [
    Among {
        s: &S_8_0,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_8_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_8_2,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_8_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_9: [Among; 3] = [
    Among {
        s: &S_9_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_10: [Among; 10] = [
    Among {
        s: &S_10_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_2,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_3,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_4,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_6,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_7,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_8,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_9,
        substring_i: 0,
        result: 2,
        function: 0,
    },
];
static A_11: [Among; 3] = [
    Among {
        s: &S_11_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_11_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_11_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_12: [Among; 12] = [
    Among {
        s: &S_12_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_12_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_12_2,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_12_3,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_12_4,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_12_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_12_6,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_12_7,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_12_8,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_12_9,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_12_10,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_12_11,
        substring_i: 0,
        result: 2,
        function: 0,
    },
];
static A_13: [Among; 11] = [
    Among {
        s: &S_13_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_13_1,
        substring_i: -1,
        result: 3,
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
        result: 3,
        function: 0,
    },
    Among {
        s: &S_13_4,
        substring_i: -4,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_13_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_13_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_13_7,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_13_8,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_13_9,
        substring_i: -3,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_13_10,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_14: [Among; 2] = [
    Among {
        s: &S_14_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_14_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_15: [Among; 2] = [
    Among {
        s: &S_15_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_15_1,
        substring_i: -1,
        result: 2,
        function: 0,
    },
];

fn r_Normalize_pre(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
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
                                        ret = slice_del(z);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                2 => {
                                    {
                                        ret = slice_from_s(z, 1, &S_0);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                3 => {
                                    {
                                        ret = slice_from_s(z, 1, &S_1);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                4 => {
                                    {
                                        ret = slice_from_s(z, 1, &S_2);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                5 => {
                                    {
                                        ret = slice_from_s(z, 1, &S_3);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                6 => {
                                    {
                                        ret = slice_from_s(z, 1, &S_4);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                7 => {
                                    {
                                        ret = slice_from_s(z, 1, &S_5);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                8 => {
                                    {
                                        ret = slice_from_s(z, 1, &S_6);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                9 => {
                                    {
                                        ret = slice_from_s(z, 1, &S_7);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                10 => {
                                    {
                                        ret = slice_from_s(z, 1, &S_8);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                11 => {
                                    {
                                        ret = slice_from_s(z, 1, &S_9);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                12 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_10);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                13 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_11);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                14 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_12);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                15 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_13);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                16 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_14);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                17 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_15);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                18 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_16);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                19 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_17);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                20 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_18);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                21 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_19);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                22 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_20);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                23 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_21);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                24 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_22);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                25 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_23);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                26 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_24);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                27 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_25);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                28 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_26);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                29 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_27);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                30 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_28);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                31 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_29);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                32 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_30);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                33 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_31);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                34 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_32);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                35 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_33);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                36 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_34);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                37 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_35);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                38 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_36);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                39 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_37);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                40 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_38);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                41 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_39);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                42 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_40);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                43 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_41);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                44 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_42);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                45 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_43);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                46 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_44);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                47 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_45);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                48 => {
                                    {
                                        ret = slice_from_s(z, 4, &S_46);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                49 => {
                                    {
                                        ret = slice_from_s(z, 4, &S_47);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                50 => {
                                    {
                                        ret = slice_from_s(z, 4, &S_48);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                51 => {
                                    {
                                        ret = slice_from_s(z, 4, &S_49);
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
                    z.c = v_3;
                    {
                        ret = skip_utf8(&z.p, z.c, z.l, 1);
                        if (ret < 0) {
                            break 'lab1;
                        }
                        z.c = ret;
                    }
                    break 'l2;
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

fn r_Normalize_post(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    {
        v_1 = z.c;
        z.lb = z.c;
        z.c = z.l;
        z.ket = z.c;
        'lab0: {
            if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 5))
                || !(((124 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
            {
                break 'lab0;
            }
            if !(find_among_b(z, &A_1, None) != 0) {
                break 'lab0;
            }
            z.bra = z.c;
            {
                ret = slice_from_s(z, 2, &S_50);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = z.lb;
        }
        z.c = v_1;
    }
    {
        v_2 = z.c;
        'l1: loop {
            v_3 = z.c;
            'lab2: {
                'l2: loop {
                    v_4 = z.c;
                    z.bra = z.c;
                    'lab3: {
                        if ((((z.c + 1) >= z.l) || (((z.p[(z.c + 1) as usize] as i32) >> 5) != 5))
                            || !(((124 >> ((z.p[(z.c + 1) as usize] as i32) & 31)) & 1) != 0))
                        {
                            break 'lab3;
                        }
                        among_var = find_among(z, &A_2, None);
                        if !(among_var != 0) {
                            break 'lab3;
                        }
                        z.ket = z.c;
                        'l3: {
                            match among_var {
                                1 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_51);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                2 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_52);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                3 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_53);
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
                    z.c = v_4;
                    {
                        ret = skip_utf8(&z.p, z.c, z.l, 1);
                        if (ret < 0) {
                            break 'lab2;
                        }
                        z.c = ret;
                    }
                    break 'l2;
                }
                continue 'l1;
            }
            z.c = v_3;
            break 'l1;
        }
        z.c = v_2;
    }
    return 1;
}

fn r_Checks1(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    z.bra = z.c;
    if (((z.c + 3) >= z.l)
        || (((z.p[(z.c + 3) as usize] as i32) != 132) && ((z.p[(z.c + 3) as usize] as i32) != 167)))
    {
        return 0;
    }
    among_var = find_among(z, &A_3, None);
    if !(among_var != 0) {
        return 0;
    }
    z.ket = z.c;
    'l1: {
        match among_var {
            1 => {
                if (len_utf8(&z.p) <= 4) {
                    return 0;
                }
                z.x.b_is_noun = 1;
                z.x.b_is_verb = 0;
                z.x.b_is_defined = 1;
                break 'l1;
            }
            2 => {
                if (len_utf8(&z.p) <= 3) {
                    return 0;
                }
                z.x.b_is_noun = 1;
                z.x.b_is_verb = 0;
                z.x.b_is_defined = 1;
                break 'l1;
            }
            _ => {}
        }
    }
    return 1;
}

fn r_Prefix_Step1(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.bra = z.c;
    if ((((z.c + 3) >= z.l) || (((z.p[(z.c + 3) as usize] as i32) >> 5) != 5))
        || !(((188 >> ((z.p[(z.c + 3) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among(z, &A_4, None);
    if !(among_var != 0) {
        return 0;
    }
    z.ket = z.c;
    'l1: {
        match among_var {
            1 => {
                if (len_utf8(&z.p) <= 3) {
                    return 0;
                }
                {
                    ret = slice_from_s(z, 2, &S_54);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                if (len_utf8(&z.p) <= 3) {
                    return 0;
                }
                {
                    ret = slice_from_s(z, 2, &S_55);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                if (len_utf8(&z.p) <= 3) {
                    return 0;
                }
                {
                    ret = slice_from_s(z, 2, &S_56);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                if (len_utf8(&z.p) <= 3) {
                    return 0;
                }
                {
                    ret = slice_from_s(z, 2, &S_57);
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

fn r_Prefix_Step2(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.bra = z.c;
    if (((z.c + 1) >= z.l)
        || (((z.p[(z.c + 1) as usize] as i32) != 129) && ((z.p[(z.c + 1) as usize] as i32) != 136)))
    {
        return 0;
    }
    if !(find_among(z, &A_5, None) != 0) {
        return 0;
    }
    z.ket = z.c;
    if (len_utf8(&z.p) <= 3) {
        return 0;
    }
    {
        v_1 = z.c;
        'lab0: {
            if !(eq_s(z, 2, &S_58) != 0) {
                break 'lab0;
            }
            return 0;
        }
        z.c = v_1;
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_Prefix_Step3a_Noun(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.bra = z.c;
    if (((z.c + 3) >= z.l)
        || (((z.p[(z.c + 3) as usize] as i32) != 132) && ((z.p[(z.c + 3) as usize] as i32) != 167)))
    {
        return 0;
    }
    among_var = find_among(z, &A_6, None);
    if !(among_var != 0) {
        return 0;
    }
    z.ket = z.c;
    'l1: {
        match among_var {
            1 => {
                if (len_utf8(&z.p) <= 5) {
                    return 0;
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
                if (len_utf8(&z.p) <= 4) {
                    return 0;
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
    return 1;
}

fn r_Prefix_Step3b_Noun(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.bra = z.c;
    if (((z.c + 1) >= z.l)
        || (((z.p[(z.c + 1) as usize] as i32) != 168) && ((z.p[(z.c + 1) as usize] as i32) != 131)))
    {
        return 0;
    }
    among_var = find_among(z, &A_7, None);
    if !(among_var != 0) {
        return 0;
    }
    z.ket = z.c;
    'l1: {
        match among_var {
            1 => {
                if (len_utf8(&z.p) <= 3) {
                    return 0;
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
                if (len_utf8(&z.p) <= 3) {
                    return 0;
                }
                {
                    ret = slice_from_s(z, 2, &S_59);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                if (len_utf8(&z.p) <= 3) {
                    return 0;
                }
                {
                    ret = slice_from_s(z, 2, &S_60);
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

fn r_Prefix_Step3_Verb(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.bra = z.c;
    among_var = find_among(z, &A_8, None);
    if !(among_var != 0) {
        return 0;
    }
    z.ket = z.c;
    'l1: {
        match among_var {
            1 => {
                if (len_utf8(&z.p) <= 4) {
                    return 0;
                }
                {
                    ret = slice_from_s(z, 2, &S_61);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                if (len_utf8(&z.p) <= 4) {
                    return 0;
                }
                {
                    ret = slice_from_s(z, 2, &S_62);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                if (len_utf8(&z.p) <= 4) {
                    return 0;
                }
                {
                    ret = slice_from_s(z, 2, &S_63);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                if (len_utf8(&z.p) <= 4) {
                    return 0;
                }
                {
                    ret = slice_from_s(z, 2, &S_64);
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

fn r_Prefix_Step4_Verb(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.bra = z.c;
    if (((z.c + 5) >= z.l) || ((z.p[(z.c + 5) as usize] as i32) != 170)) {
        return 0;
    }
    if !(find_among(z, &A_9, None) != 0) {
        return 0;
    }
    z.ket = z.c;
    if (len_utf8(&z.p) <= 4) {
        return 0;
    }
    z.x.b_is_verb = 1;
    z.x.b_is_noun = 0;
    {
        ret = slice_from_s(z, 6, &S_65);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_Suffix_Noun_Step1a(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    among_var = find_among_b(z, &A_10, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                if (len_utf8(&z.p) < 4) {
                    return 0;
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
                if (len_utf8(&z.p) < 5) {
                    return 0;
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
                if (len_utf8(&z.p) < 6) {
                    return 0;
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
    return 1;
}

fn r_Suffix_Noun_Step1b(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(eq_s_b(z, 2, &S_66) != 0) {
        return 0;
    }
    z.bra = z.c;
    if (len_utf8(&z.p) <= 5) {
        return 0;
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_Suffix_Noun_Step2a(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(find_among_b(z, &A_11, None) != 0) {
        return 0;
    }
    z.bra = z.c;
    if (len_utf8(&z.p) <= 4) {
        return 0;
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_Suffix_Noun_Step2b(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(eq_s_b(z, 4, &S_67) != 0) {
        return 0;
    }
    z.bra = z.c;
    if (len_utf8(&z.p) < 5) {
        return 0;
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_Suffix_Noun_Step2c1(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(eq_s_b(z, 2, &S_68) != 0) {
        return 0;
    }
    z.bra = z.c;
    if (len_utf8(&z.p) < 4) {
        return 0;
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_Suffix_Noun_Step2c2(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(eq_s_b(z, 2, &S_69) != 0) {
        return 0;
    }
    z.bra = z.c;
    if (len_utf8(&z.p) < 4) {
        return 0;
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_Suffix_Noun_Step3(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(eq_s_b(z, 2, &S_70) != 0) {
        return 0;
    }
    z.bra = z.c;
    if (len_utf8(&z.p) < 3) {
        return 0;
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_Suffix_Verb_Step1(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    among_var = find_among_b(z, &A_12, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                if (len_utf8(&z.p) < 4) {
                    return 0;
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
                if (len_utf8(&z.p) < 5) {
                    return 0;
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
                if (len_utf8(&z.p) < 6) {
                    return 0;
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
    return 1;
}

fn r_Suffix_Verb_Step2a(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    among_var = find_among_b(z, &A_13, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                if (len_utf8(&z.p) < 4) {
                    return 0;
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
                if (len_utf8(&z.p) < 5) {
                    return 0;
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
                if (len_utf8(&z.p) <= 5) {
                    return 0;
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
                if (len_utf8(&z.p) < 6) {
                    return 0;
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
    return 1;
}

fn r_Suffix_Verb_Step2b(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c - 3) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 133) && ((z.p[(z.c - 1) as usize] as i32) != 167)))
    {
        return 0;
    }
    if !(find_among_b(z, &A_14, None) != 0) {
        return 0;
    }
    z.bra = z.c;
    if (len_utf8(&z.p) < 5) {
        return 0;
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_Suffix_Verb_Step2c(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c - 1) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 136)) {
        return 0;
    }
    among_var = find_among_b(z, &A_15, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                if (len_utf8(&z.p) < 4) {
                    return 0;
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
                if (len_utf8(&z.p) < 6) {
                    return 0;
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
    return 1;
}

fn r_Suffix_All_alef_maqsura(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(eq_s_b(z, 2, &S_71) != 0) {
        return 0;
    }
    z.bra = z.c;
    {
        ret = slice_from_s(z, 2, &S_72);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

pub fn stem(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_10: i32 = 0;
    let mut v_11: i32 = 0;
    let mut v_12: i32 = 0;
    let mut v_13: i32 = 0;
    let mut v_14: i32 = 0;
    let mut v_15: i32 = 0;
    let mut v_16: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    let mut v_8: i32 = 0;
    let mut v_9: i32 = 0;
    z.x.b_is_noun = 1;
    z.x.b_is_verb = 1;
    z.x.b_is_defined = 0;
    {
        v_1 = z.c;
        {
            ret = r_Checks1(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_1;
    }
    {
        ret = r_Normalize_pre(z);
        if (ret < 0) {
            return ret;
        }
    }
    z.lb = z.c;
    z.c = z.l;
    {
        v_2 = (z.l - z.c);
        'lab0: {
            'l1: loop {
                v_3 = (z.l - z.c);
                'lab1: {
                    if !(z.x.b_is_verb != 0) {
                        break 'lab1;
                    }
                    'l2: loop {
                        v_4 = (z.l - z.c);
                        'lab2: {
                            {
                                v_5 = 1;
                                'l3: loop {
                                    v_6 = (z.l - z.c);
                                    'lab3: {
                                        {
                                            ret = r_Suffix_Verb_Step1(z);
                                            if (ret == 0) {
                                                break 'lab3;
                                            }
                                            if (ret < 0) {
                                                return ret;
                                            }
                                        }
                                        v_5 -= 1;
                                        continue 'l3;
                                    }
                                    z.c = (z.l - v_6);
                                    break 'l3;
                                }
                                if (v_5 > 0) {
                                    break 'lab2;
                                }
                            }
                            'l4: loop {
                                v_7 = (z.l - z.c);
                                'lab4: {
                                    {
                                        ret = r_Suffix_Verb_Step2a(z);
                                        if (ret == 0) {
                                            break 'lab4;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l4;
                                }
                                z.c = (z.l - v_7);
                                'lab5: {
                                    {
                                        ret = r_Suffix_Verb_Step2c(z);
                                        if (ret == 0) {
                                            break 'lab5;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l4;
                                }
                                z.c = (z.l - v_7);
                                {
                                    ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                                    if (ret < 0) {
                                        break 'lab2;
                                    }
                                    z.c = ret;
                                }
                                break 'l4;
                            }
                            break 'l2;
                        }
                        z.c = (z.l - v_4);
                        'lab6: {
                            {
                                ret = r_Suffix_Verb_Step2b(z);
                                if (ret == 0) {
                                    break 'lab6;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        z.c = (z.l - v_4);
                        {
                            ret = r_Suffix_Verb_Step2a(z);
                            if (ret == 0) {
                                break 'lab1;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    break 'l1;
                }
                z.c = (z.l - v_3);
                'lab7: {
                    if !(z.x.b_is_noun != 0) {
                        break 'lab7;
                    }
                    {
                        v_8 = (z.l - z.c);
                        'lab8: {
                            'l5: loop {
                                v_9 = (z.l - z.c);
                                'lab9: {
                                    {
                                        ret = r_Suffix_Noun_Step2c2(z);
                                        if (ret == 0) {
                                            break 'lab9;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l5;
                                }
                                z.c = (z.l - v_9);
                                'lab10: {
                                    if (z.x.b_is_defined != 0) {
                                        break 'lab10;
                                    }
                                    {
                                        ret = r_Suffix_Noun_Step1a(z);
                                        if (ret == 0) {
                                            break 'lab10;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    'l6: loop {
                                        v_10 = (z.l - z.c);
                                        'lab11: {
                                            {
                                                ret = r_Suffix_Noun_Step2a(z);
                                                if (ret == 0) {
                                                    break 'lab11;
                                                }
                                                if (ret < 0) {
                                                    return ret;
                                                }
                                            }
                                            break 'l6;
                                        }
                                        z.c = (z.l - v_10);
                                        'lab12: {
                                            {
                                                ret = r_Suffix_Noun_Step2b(z);
                                                if (ret == 0) {
                                                    break 'lab12;
                                                }
                                                if (ret < 0) {
                                                    return ret;
                                                }
                                            }
                                            break 'l6;
                                        }
                                        z.c = (z.l - v_10);
                                        'lab13: {
                                            {
                                                ret = r_Suffix_Noun_Step2c1(z);
                                                if (ret == 0) {
                                                    break 'lab13;
                                                }
                                                if (ret < 0) {
                                                    return ret;
                                                }
                                            }
                                            break 'l6;
                                        }
                                        z.c = (z.l - v_10);
                                        {
                                            ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                                            if (ret < 0) {
                                                break 'lab10;
                                            }
                                            z.c = ret;
                                        }
                                        break 'l6;
                                    }
                                    break 'l5;
                                }
                                z.c = (z.l - v_9);
                                'lab14: {
                                    {
                                        ret = r_Suffix_Noun_Step1b(z);
                                        if (ret == 0) {
                                            break 'lab14;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    'l7: loop {
                                        v_11 = (z.l - z.c);
                                        'lab15: {
                                            {
                                                ret = r_Suffix_Noun_Step2a(z);
                                                if (ret == 0) {
                                                    break 'lab15;
                                                }
                                                if (ret < 0) {
                                                    return ret;
                                                }
                                            }
                                            break 'l7;
                                        }
                                        z.c = (z.l - v_11);
                                        'lab16: {
                                            {
                                                ret = r_Suffix_Noun_Step2b(z);
                                                if (ret == 0) {
                                                    break 'lab16;
                                                }
                                                if (ret < 0) {
                                                    return ret;
                                                }
                                            }
                                            break 'l7;
                                        }
                                        z.c = (z.l - v_11);
                                        {
                                            ret = r_Suffix_Noun_Step2c1(z);
                                            if (ret == 0) {
                                                break 'lab14;
                                            }
                                            if (ret < 0) {
                                                return ret;
                                            }
                                        }
                                        break 'l7;
                                    }
                                    break 'l5;
                                }
                                z.c = (z.l - v_9);
                                'lab17: {
                                    if (z.x.b_is_defined != 0) {
                                        break 'lab17;
                                    }
                                    {
                                        ret = r_Suffix_Noun_Step2a(z);
                                        if (ret == 0) {
                                            break 'lab17;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l5;
                                }
                                z.c = (z.l - v_9);
                                {
                                    ret = r_Suffix_Noun_Step2b(z);
                                    if (ret == 0) {
                                        z.c = (z.l - v_8);
                                        break 'lab8;
                                    }
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                break 'l5;
                            }
                        }
                    }
                    {
                        ret = r_Suffix_Noun_Step3(z);
                        if (ret == 0) {
                            break 'lab7;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l1;
                }
                z.c = (z.l - v_3);
                {
                    ret = r_Suffix_All_alef_maqsura(z);
                    if (ret == 0) {
                        break 'lab0;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
        }
        z.c = (z.l - v_2);
    }
    z.c = z.lb;
    {
        v_12 = z.c;
        {
            v_13 = z.c;
            'lab19: {
                {
                    ret = r_Prefix_Step1(z);
                    if (ret == 0) {
                        z.c = v_13;
                        break 'lab19;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
            }
        }
        {
            v_14 = z.c;
            'lab20: {
                {
                    ret = r_Prefix_Step2(z);
                    if (ret == 0) {
                        z.c = v_14;
                        break 'lab20;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
            }
        }
        'lab18: {
            'l8: loop {
                v_15 = z.c;
                'lab21: {
                    {
                        ret = r_Prefix_Step3a_Noun(z);
                        if (ret == 0) {
                            break 'lab21;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l8;
                }
                z.c = v_15;
                'lab22: {
                    if !(z.x.b_is_noun != 0) {
                        break 'lab22;
                    }
                    {
                        ret = r_Prefix_Step3b_Noun(z);
                        if (ret == 0) {
                            break 'lab22;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l8;
                }
                z.c = v_15;
                if !(z.x.b_is_verb != 0) {
                    break 'lab18;
                }
                {
                    v_16 = z.c;
                    'lab23: {
                        {
                            ret = r_Prefix_Step3_Verb(z);
                            if (ret == 0) {
                                z.c = v_16;
                                break 'lab23;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                    }
                }
                {
                    ret = r_Prefix_Step4_Verb(z);
                    if (ret == 0) {
                        break 'lab18;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l8;
            }
        }
        z.c = v_12;
    }
    {
        ret = r_Normalize_post(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}
