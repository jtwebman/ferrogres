//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_lithuanian.c`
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

static S_0: [u8; 5] = [97, 105, 116, 196, 151];
static S_1: [u8; 5] = [117, 111, 116, 196, 151];
static S_2: [u8; 7] = [196, 151, 106, 105, 109, 97, 115];
static S_3: [u8; 4] = [101, 115, 121, 115];
static S_4: [u8; 4] = [97, 115, 121, 115];
static S_5: [u8; 6] = [97, 118, 105, 109, 97, 115];
static S_6: [u8; 6] = [111, 106, 105, 109, 97, 115];
static S_7: [u8; 6] = [111, 107, 97, 116, 196, 151];
static S_8: [u8; 1] = [116];
static S_9: [u8; 1] = [100];
static S_10: [u8; 2] = [103, 100];
static S_11: [u8; 1] = [103];
static S_0_0: [u8; 1] = [97];
static S_0_1: [u8; 2] = [105, 97];
static S_0_2: [u8; 4] = [111, 115, 110, 97];
static S_0_3: [u8; 5] = [105, 111, 115, 110, 97];
static S_0_4: [u8; 5] = [117, 111, 115, 110, 97];
static S_0_5: [u8; 6] = [105, 117, 111, 115, 110, 97];
static S_0_6: [u8; 4] = [121, 115, 110, 97];
static S_0_7: [u8; 5] = [196, 151, 115, 110, 97];
static S_0_8: [u8; 1] = [101];
static S_0_9: [u8; 2] = [105, 101];
static S_0_10: [u8; 4] = [101, 110, 105, 101];
static S_0_11: [u8; 3] = [111, 106, 101];
static S_0_12: [u8; 4] = [105, 111, 106, 101];
static S_0_13: [u8; 3] = [117, 106, 101];
static S_0_14: [u8; 4] = [105, 117, 106, 101];
static S_0_15: [u8; 3] = [121, 106, 101];
static S_0_16: [u8; 5] = [101, 110, 121, 106, 101];
static S_0_17: [u8; 4] = [196, 151, 106, 101];
static S_0_18: [u8; 3] = [97, 109, 101];
static S_0_19: [u8; 4] = [105, 97, 109, 101];
static S_0_20: [u8; 4] = [115, 105, 109, 101];
static S_0_21: [u8; 3] = [111, 109, 101];
static S_0_22: [u8; 4] = [196, 151, 109, 101];
static S_0_23: [u8; 7] = [116, 117, 109, 196, 151, 109, 101];
static S_0_24: [u8; 3] = [111, 115, 101];
static S_0_25: [u8; 4] = [105, 111, 115, 101];
static S_0_26: [u8; 4] = [117, 111, 115, 101];
static S_0_27: [u8; 5] = [105, 117, 111, 115, 101];
static S_0_28: [u8; 3] = [121, 115, 101];
static S_0_29: [u8; 5] = [101, 110, 121, 115, 101];
static S_0_30: [u8; 4] = [196, 151, 115, 101];
static S_0_31: [u8; 3] = [97, 116, 101];
static S_0_32: [u8; 4] = [105, 97, 116, 101];
static S_0_33: [u8; 3] = [105, 116, 101];
static S_0_34: [u8; 4] = [107, 105, 116, 101];
static S_0_35: [u8; 4] = [115, 105, 116, 101];
static S_0_36: [u8; 3] = [111, 116, 101];
static S_0_37: [u8; 4] = [116, 117, 116, 101];
static S_0_38: [u8; 4] = [196, 151, 116, 101];
static S_0_39: [u8; 7] = [116, 117, 109, 196, 151, 116, 101];
static S_0_40: [u8; 1] = [105];
static S_0_41: [u8; 2] = [97, 105];
static S_0_42: [u8; 3] = [105, 97, 105];
static S_0_43: [u8; 2] = [101, 105];
static S_0_44: [u8; 5] = [116, 117, 109, 101, 105];
static S_0_45: [u8; 2] = [107, 105];
static S_0_46: [u8; 3] = [105, 109, 105];
static S_0_47: [u8; 3] = [117, 109, 105];
static S_0_48: [u8; 4] = [105, 117, 109, 105];
static S_0_49: [u8; 2] = [115, 105];
static S_0_50: [u8; 3] = [97, 115, 105];
static S_0_51: [u8; 4] = [105, 97, 115, 105];
static S_0_52: [u8; 3] = [101, 115, 105];
static S_0_53: [u8; 4] = [105, 101, 115, 105];
static S_0_54: [u8; 5] = [115, 105, 101, 115, 105];
static S_0_55: [u8; 3] = [105, 115, 105];
static S_0_56: [u8; 4] = [97, 105, 115, 105];
static S_0_57: [u8; 4] = [101, 105, 115, 105];
static S_0_58: [u8; 7] = [116, 117, 109, 101, 105, 115, 105];
static S_0_59: [u8; 4] = [117, 105, 115, 105];
static S_0_60: [u8; 3] = [111, 115, 105];
static S_0_61: [u8; 6] = [196, 151, 106, 111, 115, 105];
static S_0_62: [u8; 4] = [117, 111, 115, 105];
static S_0_63: [u8; 5] = [105, 117, 111, 115, 105];
static S_0_64: [u8; 6] = [115, 105, 117, 111, 115, 105];
static S_0_65: [u8; 3] = [117, 115, 105];
static S_0_66: [u8; 4] = [97, 117, 115, 105];
static S_0_67: [u8; 7] = [196, 141, 105, 97, 117, 115, 105];
static S_0_68: [u8; 4] = [196, 133, 115, 105];
static S_0_69: [u8; 4] = [196, 151, 115, 105];
static S_0_70: [u8; 4] = [197, 179, 115, 105];
static S_0_71: [u8; 5] = [116, 197, 179, 115, 105];
static S_0_72: [u8; 2] = [116, 105];
static S_0_73: [u8; 4] = [101, 110, 116, 105];
static S_0_74: [u8; 4] = [105, 110, 116, 105];
static S_0_75: [u8; 3] = [111, 116, 105];
static S_0_76: [u8; 4] = [105, 111, 116, 105];
static S_0_77: [u8; 4] = [117, 111, 116, 105];
static S_0_78: [u8; 5] = [105, 117, 111, 116, 105];
static S_0_79: [u8; 4] = [97, 117, 116, 105];
static S_0_80: [u8; 5] = [105, 97, 117, 116, 105];
static S_0_81: [u8; 3] = [121, 116, 105];
static S_0_82: [u8; 4] = [196, 151, 116, 105];
static S_0_83: [u8; 7] = [116, 101, 108, 196, 151, 116, 105];
static S_0_84: [u8; 6] = [105, 110, 196, 151, 116, 105];
static S_0_85: [u8; 7] = [116, 101, 114, 196, 151, 116, 105];
static S_0_86: [u8; 2] = [117, 105];
static S_0_87: [u8; 3] = [105, 117, 105];
static S_0_88: [u8; 5] = [101, 110, 105, 117, 105];
static S_0_89: [u8; 2] = [111, 106];
static S_0_90: [u8; 3] = [196, 151, 106];
static S_0_91: [u8; 1] = [107];
static S_0_92: [u8; 2] = [97, 109];
static S_0_93: [u8; 3] = [105, 97, 109];
static S_0_94: [u8; 3] = [105, 101, 109];
static S_0_95: [u8; 2] = [105, 109];
static S_0_96: [u8; 3] = [115, 105, 109];
static S_0_97: [u8; 2] = [111, 109];
static S_0_98: [u8; 3] = [116, 117, 109];
static S_0_99: [u8; 3] = [196, 151, 109];
static S_0_100: [u8; 6] = [116, 117, 109, 196, 151, 109];
static S_0_101: [u8; 2] = [97, 110];
static S_0_102: [u8; 2] = [111, 110];
static S_0_103: [u8; 3] = [105, 111, 110];
static S_0_104: [u8; 2] = [117, 110];
static S_0_105: [u8; 3] = [105, 117, 110];
static S_0_106: [u8; 3] = [196, 151, 110];
static S_0_107: [u8; 1] = [111];
static S_0_108: [u8; 2] = [105, 111];
static S_0_109: [u8; 4] = [101, 110, 105, 111];
static S_0_110: [u8; 4] = [196, 151, 106, 111];
static S_0_111: [u8; 2] = [117, 111];
static S_0_112: [u8; 1] = [115];
static S_0_113: [u8; 2] = [97, 115];
static S_0_114: [u8; 3] = [105, 97, 115];
static S_0_115: [u8; 2] = [101, 115];
static S_0_116: [u8; 3] = [105, 101, 115];
static S_0_117: [u8; 2] = [105, 115];
static S_0_118: [u8; 3] = [97, 105, 115];
static S_0_119: [u8; 4] = [105, 97, 105, 115];
static S_0_120: [u8; 6] = [116, 117, 109, 101, 105, 115];
static S_0_121: [u8; 4] = [105, 109, 105, 115];
static S_0_122: [u8; 6] = [101, 110, 105, 109, 105, 115];
static S_0_123: [u8; 4] = [111, 109, 105, 115];
static S_0_124: [u8; 5] = [105, 111, 109, 105, 115];
static S_0_125: [u8; 4] = [117, 109, 105, 115];
static S_0_126: [u8; 5] = [196, 151, 109, 105, 115];
static S_0_127: [u8; 4] = [101, 110, 105, 115];
static S_0_128: [u8; 4] = [97, 115, 105, 115];
static S_0_129: [u8; 4] = [121, 115, 105, 115];
static S_0_130: [u8; 3] = [97, 109, 115];
static S_0_131: [u8; 4] = [105, 97, 109, 115];
static S_0_132: [u8; 4] = [105, 101, 109, 115];
static S_0_133: [u8; 3] = [105, 109, 115];
static S_0_134: [u8; 5] = [101, 110, 105, 109, 115];
static S_0_135: [u8; 3] = [111, 109, 115];
static S_0_136: [u8; 4] = [105, 111, 109, 115];
static S_0_137: [u8; 3] = [117, 109, 115];
static S_0_138: [u8; 4] = [196, 151, 109, 115];
static S_0_139: [u8; 3] = [101, 110, 115];
static S_0_140: [u8; 2] = [111, 115];
static S_0_141: [u8; 3] = [105, 111, 115];
static S_0_142: [u8; 3] = [117, 111, 115];
static S_0_143: [u8; 4] = [105, 117, 111, 115];
static S_0_144: [u8; 2] = [117, 115];
static S_0_145: [u8; 3] = [97, 117, 115];
static S_0_146: [u8; 4] = [105, 97, 117, 115];
static S_0_147: [u8; 3] = [105, 117, 115];
static S_0_148: [u8; 2] = [121, 115];
static S_0_149: [u8; 4] = [101, 110, 121, 115];
static S_0_150: [u8; 3] = [196, 133, 115];
static S_0_151: [u8; 4] = [105, 196, 133, 115];
static S_0_152: [u8; 3] = [196, 151, 115];
static S_0_153: [u8; 5] = [97, 109, 196, 151, 115];
static S_0_154: [u8; 6] = [105, 97, 109, 196, 151, 115];
static S_0_155: [u8; 5] = [105, 109, 196, 151, 115];
static S_0_156: [u8; 6] = [107, 105, 109, 196, 151, 115];
static S_0_157: [u8; 6] = [115, 105, 109, 196, 151, 115];
static S_0_158: [u8; 5] = [111, 109, 196, 151, 115];
static S_0_159: [u8; 6] = [196, 151, 109, 196, 151, 115];
static S_0_160: [u8; 9] = [116, 117, 109, 196, 151, 109, 196, 151, 115];
static S_0_161: [u8; 5] = [97, 116, 196, 151, 115];
static S_0_162: [u8; 6] = [105, 97, 116, 196, 151, 115];
static S_0_163: [u8; 6] = [115, 105, 116, 196, 151, 115];
static S_0_164: [u8; 5] = [111, 116, 196, 151, 115];
static S_0_165: [u8; 6] = [196, 151, 116, 196, 151, 115];
static S_0_166: [u8; 9] = [116, 117, 109, 196, 151, 116, 196, 151, 115];
static S_0_167: [u8; 3] = [197, 171, 115];
static S_0_168: [u8; 3] = [196, 175, 115];
static S_0_169: [u8; 4] = [116, 197, 179, 115];
static S_0_170: [u8; 2] = [97, 116];
static S_0_171: [u8; 3] = [105, 97, 116];
static S_0_172: [u8; 2] = [105, 116];
static S_0_173: [u8; 3] = [115, 105, 116];
static S_0_174: [u8; 2] = [111, 116];
static S_0_175: [u8; 3] = [196, 151, 116];
static S_0_176: [u8; 6] = [116, 117, 109, 196, 151, 116];
static S_0_177: [u8; 1] = [117];
static S_0_178: [u8; 2] = [97, 117];
static S_0_179: [u8; 3] = [105, 97, 117];
static S_0_180: [u8; 5] = [196, 141, 105, 97, 117];
static S_0_181: [u8; 2] = [105, 117];
static S_0_182: [u8; 4] = [101, 110, 105, 117];
static S_0_183: [u8; 3] = [115, 105, 117];
static S_0_184: [u8; 1] = [121];
static S_0_185: [u8; 2] = [196, 133];
static S_0_186: [u8; 3] = [105, 196, 133];
static S_0_187: [u8; 2] = [196, 151];
static S_0_188: [u8; 2] = [196, 153];
static S_0_189: [u8; 2] = [196, 175];
static S_0_190: [u8; 4] = [101, 110, 196, 175];
static S_0_191: [u8; 2] = [197, 179];
static S_0_192: [u8; 3] = [105, 197, 179];
static S_1_0: [u8; 3] = [105, 110, 103];
static S_1_1: [u8; 2] = [97, 106];
static S_1_2: [u8; 3] = [105, 97, 106];
static S_1_3: [u8; 3] = [105, 101, 106];
static S_1_4: [u8; 2] = [111, 106];
static S_1_5: [u8; 3] = [105, 111, 106];
static S_1_6: [u8; 3] = [117, 111, 106];
static S_1_7: [u8; 4] = [105, 117, 111, 106];
static S_1_8: [u8; 3] = [97, 117, 106];
static S_1_9: [u8; 3] = [196, 133, 106];
static S_1_10: [u8; 4] = [105, 196, 133, 106];
static S_1_11: [u8; 3] = [196, 151, 106];
static S_1_12: [u8; 3] = [197, 179, 106];
static S_1_13: [u8; 4] = [105, 197, 179, 106];
static S_1_14: [u8; 2] = [111, 107];
static S_1_15: [u8; 3] = [105, 111, 107];
static S_1_16: [u8; 3] = [105, 117, 107];
static S_1_17: [u8; 5] = [117, 108, 105, 117, 107];
static S_1_18: [u8; 6] = [117, 196, 141, 105, 117, 107];
static S_1_19: [u8; 4] = [105, 197, 161, 107];
static S_1_20: [u8; 3] = [105, 117, 108];
static S_1_21: [u8; 2] = [121, 108];
static S_1_22: [u8; 3] = [196, 151, 108];
static S_1_23: [u8; 2] = [97, 109];
static S_1_24: [u8; 3] = [100, 97, 109];
static S_1_25: [u8; 3] = [106, 97, 109];
static S_1_26: [u8; 4] = [122, 103, 97, 110];
static S_1_27: [u8; 3] = [97, 105, 110];
static S_1_28: [u8; 3] = [101, 115, 110];
static S_1_29: [u8; 2] = [111, 112];
static S_1_30: [u8; 3] = [105, 111, 112];
static S_1_31: [u8; 3] = [105, 97, 115];
static S_1_32: [u8; 3] = [105, 101, 115];
static S_1_33: [u8; 3] = [97, 105, 115];
static S_1_34: [u8; 4] = [105, 97, 105, 115];
static S_1_35: [u8; 2] = [111, 115];
static S_1_36: [u8; 3] = [105, 111, 115];
static S_1_37: [u8; 3] = [117, 111, 115];
static S_1_38: [u8; 4] = [105, 117, 111, 115];
static S_1_39: [u8; 3] = [97, 117, 115];
static S_1_40: [u8; 4] = [105, 97, 117, 115];
static S_1_41: [u8; 3] = [196, 133, 115];
static S_1_42: [u8; 4] = [105, 196, 133, 115];
static S_1_43: [u8; 3] = [196, 153, 115];
static S_1_44: [u8; 7] = [117, 116, 196, 151, 97, 105, 116];
static S_1_45: [u8; 3] = [97, 110, 116];
static S_1_46: [u8; 4] = [105, 97, 110, 116];
static S_1_47: [u8; 5] = [115, 105, 97, 110, 116];
static S_1_48: [u8; 3] = [105, 110, 116];
static S_1_49: [u8; 2] = [111, 116];
static S_1_50: [u8; 3] = [117, 111, 116];
static S_1_51: [u8; 4] = [105, 117, 111, 116];
static S_1_52: [u8; 2] = [121, 116];
static S_1_53: [u8; 3] = [196, 151, 116];
static S_1_54: [u8; 5] = [121, 107, 197, 161, 116];
static S_1_55: [u8; 3] = [105, 97, 117];
static S_1_56: [u8; 3] = [100, 97, 118];
static S_1_57: [u8; 2] = [115, 118];
static S_1_58: [u8; 3] = [197, 161, 118];
static S_1_59: [u8; 6] = [121, 107, 197, 161, 196, 141];
static S_1_60: [u8; 2] = [196, 153];
static S_1_61: [u8; 5] = [196, 151, 106, 196, 153];
static S_2_0: [u8; 5] = [111, 106, 105, 109, 101];
static S_2_1: [u8; 6] = [196, 151, 106, 105, 109, 101];
static S_2_2: [u8; 5] = [97, 118, 105, 109, 101];
static S_2_3: [u8; 5] = [111, 107, 97, 116, 101];
static S_2_4: [u8; 4] = [97, 105, 116, 101];
static S_2_5: [u8; 4] = [117, 111, 116, 101];
static S_2_6: [u8; 5] = [97, 115, 105, 117, 115];
static S_2_7: [u8; 7] = [111, 107, 97, 116, 196, 151, 115];
static S_2_8: [u8; 6] = [97, 105, 116, 196, 151, 115];
static S_2_9: [u8; 6] = [117, 111, 116, 196, 151, 115];
static S_2_10: [u8; 4] = [101, 115, 105, 117];
static S_3_0: [u8; 2] = [196, 141];
static S_3_1: [u8; 3] = [100, 197, 190];
static G_V: [u8; 35] = [
    17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 16, 0, 64, 1, 0, 64, 0, 0, 0, 0,
    0, 0, 0, 4, 4,
];
static A_0: [Among; 193] = [
    Among {
        s: &S_0_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_2,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_3,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_4,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_5,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_6,
        substring_i: -6,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_7,
        substring_i: -7,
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
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_10,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_11,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_12,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_13,
        substring_i: -5,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_14,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_15,
        substring_i: -7,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_16,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_17,
        substring_i: -9,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_18,
        substring_i: -10,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_19,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_20,
        substring_i: -12,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_21,
        substring_i: -13,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_22,
        substring_i: -14,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_23,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_24,
        substring_i: -16,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_25,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_26,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_27,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_28,
        substring_i: -20,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_29,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_30,
        substring_i: -22,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_31,
        substring_i: -23,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_32,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_33,
        substring_i: -25,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_34,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_35,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_36,
        substring_i: -28,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_37,
        substring_i: -29,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_38,
        substring_i: -30,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_39,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_40,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_41,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_42,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_43,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_44,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_45,
        substring_i: -5,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_46,
        substring_i: -6,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_47,
        substring_i: -7,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_48,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_49,
        substring_i: -9,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_50,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_51,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_52,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_53,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_54,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_55,
        substring_i: -6,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_56,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_57,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_58,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_59,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_60,
        substring_i: -11,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_61,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_62,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_63,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_64,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_65,
        substring_i: -16,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_66,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_67,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_68,
        substring_i: -19,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_69,
        substring_i: -20,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_70,
        substring_i: -21,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_71,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_72,
        substring_i: -32,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_73,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_74,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_75,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_76,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_77,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_78,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_79,
        substring_i: -7,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_80,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_81,
        substring_i: -9,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_82,
        substring_i: -10,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_83,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_84,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_85,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_86,
        substring_i: -46,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_87,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_88,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_89,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_90,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_91,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_92,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_93,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_94,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_95,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_96,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_97,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_98,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_99,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_100,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_101,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_102,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_103,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_104,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_105,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_106,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_107,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_108,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_109,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_110,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_111,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_112,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_113,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_114,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_115,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_116,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_117,
        substring_i: -5,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_118,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_119,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_120,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_121,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_122,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_123,
        substring_i: -6,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_124,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_125,
        substring_i: -8,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_126,
        substring_i: -9,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_127,
        substring_i: -10,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_128,
        substring_i: -11,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_129,
        substring_i: -12,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_130,
        substring_i: -18,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_131,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_132,
        substring_i: -20,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_133,
        substring_i: -21,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_134,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_135,
        substring_i: -23,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_136,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_137,
        substring_i: -25,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_138,
        substring_i: -26,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_139,
        substring_i: -27,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_140,
        substring_i: -28,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_141,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_142,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_143,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_144,
        substring_i: -32,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_145,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_146,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_147,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_148,
        substring_i: -36,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_149,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_150,
        substring_i: -38,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_151,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_152,
        substring_i: -40,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_153,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_154,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_155,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_156,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_157,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_158,
        substring_i: -6,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_159,
        substring_i: -7,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_160,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_161,
        substring_i: -9,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_162,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_163,
        substring_i: -11,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_164,
        substring_i: -12,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_165,
        substring_i: -13,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_166,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_167,
        substring_i: -55,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_168,
        substring_i: -56,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_169,
        substring_i: -57,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_170,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_171,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_172,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_173,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_174,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_175,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_176,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_177,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_178,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_179,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_180,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_181,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_182,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_183,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_184,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_185,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_186,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_187,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_188,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_189,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_190,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_191,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_192,
        substring_i: -1,
        result: -1,
        function: 0,
    },
];
static A_1: [Among; 62] = [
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
    Among {
        s: &S_1_6,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_7,
        substring_i: -1,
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
    Among {
        s: &S_1_10,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_11,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_12,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_13,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_14,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_15,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_16,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_17,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_18,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_19,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_20,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_21,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_22,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_23,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_24,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_25,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_26,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_27,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_28,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_29,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_30,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_31,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_32,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_33,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_34,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_35,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_36,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_37,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_38,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_39,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_40,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_41,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_42,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_43,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_44,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_45,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_46,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_47,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_48,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_49,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_50,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_51,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_52,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_53,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_54,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_55,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_56,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_57,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_58,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_59,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_60,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_61,
        substring_i: -1,
        result: -1,
        function: 0,
    },
];
static A_2: [Among; 11] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_2_1,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_2_2,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_2_3,
        substring_i: 0,
        result: 8,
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
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_6,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_7,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_2_8,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_9,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_10,
        substring_i: 0,
        result: 4,
        function: 0,
    },
];
static A_3: [Among; 2] = [
    Among {
        s: &S_3_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
];

fn r_step1(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        if !(find_among_b(z, &A_0, None) != 0) {
            z.lb = v_1;
            return 0;
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_step2(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            {
                if (z.c < z.x.i_p1) {
                    break 'lab0;
                }
                v_2 = z.lb;
                z.lb = z.x.i_p1;
                z.ket = z.c;
                if !(find_among_b(z, &A_1, None) != 0) {
                    z.lb = v_2;
                    break 'lab0;
                }
                z.bra = z.c;
                z.lb = v_2;
            }
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
            continue 'l1;
        }
        z.c = (z.l - v_1);
        break 'l1;
    }
    return 1;
}

fn r_fix_conflicts(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 3) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((2621472 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_2, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                {
                    ret = slice_from_s(z, 5, &S_0);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 5, &S_1);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 7, &S_2);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 4, &S_3);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            5 => {
                {
                    ret = slice_from_s(z, 4, &S_4);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            6 => {
                {
                    ret = slice_from_s(z, 6, &S_5);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            7 => {
                {
                    ret = slice_from_s(z, 6, &S_6);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            8 => {
                {
                    ret = slice_from_s(z, 6, &S_7);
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

fn r_fix_chdz(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c - 1) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 141) && ((z.p[(z.c - 1) as usize] as i32) != 190)))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_3, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                {
                    ret = slice_from_s(z, 1, &S_8);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 1, &S_9);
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

fn r_fix_gd(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(eq_s_b(z, 2, &S_10) != 0) {
        return 0;
    }
    z.bra = z.c;
    {
        ret = slice_from_s(z, 1, &S_11);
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
    z.x.i_p1 = z.l;
    {
        v_1 = z.c;
        {
            v_2 = z.c;
            'lab1: {
                if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 97)) {
                    z.c = v_2;
                    break 'lab1;
                }
                z.c += 1;
                if (len_utf8(&z.p) <= 6) {
                    z.c = v_2;
                    break 'lab1;
                }
            }
        }
        'lab0: {
            {
                ret = out_grouping_u(z, &G_V, 97, 371, 1);
                if (ret < 0) {
                    break 'lab0;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 97, 371, 1);
                if (ret < 0) {
                    break 'lab0;
                }
                z.c += ret;
            }
            z.x.i_p1 = z.c;
        }
        z.c = v_1;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        v_3 = (z.l - z.c);
        {
            ret = r_fix_conflicts(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_3);
    }
    {
        v_4 = (z.l - z.c);
        {
            ret = r_step1(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_4);
    }
    {
        v_5 = (z.l - z.c);
        {
            ret = r_fix_chdz(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_5);
    }
    {
        v_6 = (z.l - z.c);
        {
            ret = r_step2(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_6);
    }
    {
        v_7 = (z.l - z.c);
        {
            ret = r_fix_chdz(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_7);
    }
    {
        v_8 = (z.l - z.c);
        {
            ret = r_fix_gd(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_8);
    }
    z.c = z.lb;
    return 1;
}
