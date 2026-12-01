//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_irish.c`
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
    pub i_p1: i32,
    pub i_pV: i32,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 1] = [102];
static S_1: [u8; 1] = [115];
static S_2: [u8; 1] = [98];
static S_3: [u8; 1] = [99];
static S_4: [u8; 1] = [100];
static S_5: [u8; 1] = [103];
static S_6: [u8; 1] = [112];
static S_7: [u8; 1] = [116];
static S_8: [u8; 1] = [109];
static S_9: [u8; 3] = [97, 114, 99];
static S_10: [u8; 3] = [103, 105, 110];
static S_11: [u8; 4] = [103, 114, 97, 102];
static S_12: [u8; 5] = [112, 97, 105, 116, 101];
static S_13: [u8; 4] = [195, 179, 105, 100];
static S_0_0: [u8; 2] = [98, 39];
static S_0_1: [u8; 2] = [98, 104];
static S_0_2: [u8; 3] = [98, 104, 102];
static S_0_3: [u8; 2] = [98, 112];
static S_0_4: [u8; 2] = [99, 104];
static S_0_5: [u8; 2] = [100, 39];
static S_0_6: [u8; 4] = [100, 39, 102, 104];
static S_0_7: [u8; 2] = [100, 104];
static S_0_8: [u8; 2] = [100, 116];
static S_0_9: [u8; 2] = [102, 104];
static S_0_10: [u8; 2] = [103, 99];
static S_0_11: [u8; 2] = [103, 104];
static S_0_12: [u8; 2] = [104, 45];
static S_0_13: [u8; 2] = [109, 39];
static S_0_14: [u8; 2] = [109, 98];
static S_0_15: [u8; 2] = [109, 104];
static S_0_16: [u8; 2] = [110, 45];
static S_0_17: [u8; 2] = [110, 100];
static S_0_18: [u8; 2] = [110, 103];
static S_0_19: [u8; 2] = [112, 104];
static S_0_20: [u8; 2] = [115, 104];
static S_0_21: [u8; 2] = [116, 45];
static S_0_22: [u8; 2] = [116, 104];
static S_0_23: [u8; 2] = [116, 115];
static S_1_0: [u8; 7] = [195, 173, 111, 99, 104, 116, 97];
static S_1_1: [u8; 8] = [97, 195, 173, 111, 99, 104, 116, 97];
static S_1_2: [u8; 3] = [105, 114, 101];
static S_1_3: [u8; 4] = [97, 105, 114, 101];
static S_1_4: [u8; 3] = [97, 98, 104];
static S_1_5: [u8; 4] = [101, 97, 98, 104];
static S_1_6: [u8; 3] = [105, 98, 104];
static S_1_7: [u8; 4] = [97, 105, 98, 104];
static S_1_8: [u8; 3] = [97, 109, 104];
static S_1_9: [u8; 4] = [101, 97, 109, 104];
static S_1_10: [u8; 3] = [105, 109, 104];
static S_1_11: [u8; 4] = [97, 105, 109, 104];
static S_1_12: [u8; 6] = [195, 173, 111, 99, 104, 116];
static S_1_13: [u8; 7] = [97, 195, 173, 111, 99, 104, 116];
static S_1_14: [u8; 4] = [105, 114, 195, 173];
static S_1_15: [u8; 5] = [97, 105, 114, 195, 173];
static S_2_0: [u8; 9] = [195, 179, 105, 100, 101, 97, 99, 104, 97];
static S_2_1: [u8; 7] = [112, 97, 116, 97, 99, 104, 97];
static S_2_2: [u8; 5] = [97, 99, 104, 116, 97];
static S_2_3: [u8; 8] = [97, 114, 99, 97, 99, 104, 116, 97];
static S_2_4: [u8; 6] = [101, 97, 99, 104, 116, 97];
static S_2_5: [u8; 12] = [103, 114, 97, 102, 97, 195, 173, 111, 99, 104, 116, 97];
static S_2_6: [u8; 5] = [112, 97, 105, 116, 101];
static S_2_7: [u8; 3] = [97, 99, 104];
static S_2_8: [u8; 4] = [101, 97, 99, 104];
static S_2_9: [u8; 8] = [195, 179, 105, 100, 101, 97, 99, 104];
static S_2_10: [u8; 7] = [103, 105, 110, 101, 97, 99, 104];
static S_2_11: [u8; 6] = [112, 97, 116, 97, 99, 104];
static S_2_12: [u8; 10] = [103, 114, 97, 102, 97, 195, 173, 111, 99, 104];
static S_2_13: [u8; 7] = [112, 97, 116, 97, 105, 103, 104];
static S_2_14: [u8; 7] = [195, 179, 105, 100, 105, 103, 104];
static S_2_15: [u8; 8] = [97, 99, 104, 116, 195, 186, 105, 108];
static S_2_16: [u8; 9] = [101, 97, 99, 104, 116, 195, 186, 105, 108];
static S_2_17: [u8; 6] = [103, 105, 110, 101, 97, 115];
static S_2_18: [u8; 5] = [103, 105, 110, 105, 115];
static S_2_19: [u8; 4] = [97, 99, 104, 116];
static S_2_20: [u8; 7] = [97, 114, 99, 97, 99, 104, 116];
static S_2_21: [u8; 5] = [101, 97, 99, 104, 116];
static S_2_22: [u8; 11] = [103, 114, 97, 102, 97, 195, 173, 111, 99, 104, 116];
static S_2_23: [u8; 10] = [97, 114, 99, 97, 99, 104, 116, 97, 195, 173];
static S_2_24: [u8; 14] = [
    103, 114, 97, 102, 97, 195, 173, 111, 99, 104, 116, 97, 195, 173,
];
static S_3_0: [u8; 4] = [105, 109, 105, 100];
static S_3_1: [u8; 5] = [97, 105, 109, 105, 100];
static S_3_2: [u8; 5] = [195, 173, 109, 105, 100];
static S_3_3: [u8; 6] = [97, 195, 173, 109, 105, 100];
static S_3_4: [u8; 3] = [97, 100, 104];
static S_3_5: [u8; 4] = [101, 97, 100, 104];
static S_3_6: [u8; 5] = [102, 97, 105, 100, 104];
static S_3_7: [u8; 4] = [102, 105, 100, 104];
static S_3_8: [u8; 4] = [195, 161, 105, 108];
static S_3_9: [u8; 3] = [97, 105, 110];
static S_3_10: [u8; 4] = [116, 101, 97, 114];
static S_3_11: [u8; 3] = [116, 97, 114];
static G_V: [u8; 20] = [
    17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 17, 4, 2,
];
static A_0: [Among; 24] = [
    Among {
        s: &S_0_0,
        substring_i: 0,
        result: 1,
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
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_3,
        substring_i: 0,
        result: 8,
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
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_6,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_7,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_0_8,
        substring_i: 0,
        result: 9,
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
        result: 5,
        function: 0,
    },
    Among {
        s: &S_0_11,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_0_12,
        substring_i: 0,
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
        result: 4,
        function: 0,
    },
    Among {
        s: &S_0_15,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_0_16,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_17,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_0_18,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_0_19,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_0_20,
        substring_i: 0,
        result: 3,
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
        result: 9,
        function: 0,
    },
    Among {
        s: &S_0_23,
        substring_i: 0,
        result: 3,
        function: 0,
    },
];
static A_1: [Among; 16] = [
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
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_3,
        substring_i: -1,
        result: 2,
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
        substring_i: -1,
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
        substring_i: -1,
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
        substring_i: -1,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_14,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_15,
        substring_i: -1,
        result: 2,
        function: 0,
    },
];
static A_2: [Among; 25] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_2_1,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_3,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_4,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_5,
        substring_i: 0,
        result: 4,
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
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_8,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_9,
        substring_i: -1,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_2_10,
        substring_i: -2,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_2_11,
        substring_i: -4,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_12,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_2_13,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_14,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_2_15,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_16,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_17,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_2_18,
        substring_i: 0,
        result: 3,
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
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_21,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_22,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_2_23,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_24,
        substring_i: 0,
        result: 4,
        function: 0,
    },
];
static A_3: [Among; 12] = [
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
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_3_5,
        substring_i: -1,
        result: 2,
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
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_8,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_3_9,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_3_10,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_3_11,
        substring_i: 0,
        result: 2,
        function: 0,
    },
];

fn r_mark_regions(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.x.i_pV = z.l;
    z.x.i_p1 = z.l;
    z.x.i_p2 = z.l;
    {
        v_1 = z.c;
        'lab0: {
            {
                ret = out_grouping_u(z, &G_V, 97, 250, 1);
                if (ret < 0) {
                    break 'lab0;
                }
                z.c += ret;
            }
            z.x.i_pV = z.c;
            {
                ret = in_grouping_u(z, &G_V, 97, 250, 1);
                if (ret < 0) {
                    break 'lab0;
                }
                z.c += ret;
            }
            z.x.i_p1 = z.c;
            {
                ret = out_grouping_u(z, &G_V, 97, 250, 1);
                if (ret < 0) {
                    break 'lab0;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 97, 250, 1);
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

fn r_initial_morph(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.bra = z.c;
    among_var = find_among(z, &A_0, None);
    if !(among_var != 0) {
        return 0;
    }
    z.ket = z.c;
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
                    ret = slice_from_s(z, 1, &S_0);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 1, &S_1);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 1, &S_2);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            5 => {
                {
                    ret = slice_from_s(z, 1, &S_3);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            6 => {
                {
                    ret = slice_from_s(z, 1, &S_4);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            7 => {
                {
                    ret = slice_from_s(z, 1, &S_5);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            8 => {
                {
                    ret = slice_from_s(z, 1, &S_6);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            9 => {
                {
                    ret = slice_from_s(z, 1, &S_7);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            10 => {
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

fn r_RV(z: &mut Z) -> i32 {
    return ((z.x.i_pV <= z.c) as i32);
}

fn r_R1(z: &mut Z) -> i32 {
    return ((z.x.i_p1 <= z.c) as i32);
}

fn r_R2(z: &mut Z) -> i32 {
    return ((z.x.i_p2 <= z.c) as i32);
}

fn r_noun_sfx(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    among_var = find_among_b(z, &A_1, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                {
                    ret = r_R1(z);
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
                break 'l1;
            }
            2 => {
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
                break 'l1;
            }
            _ => {}
        }
    }
    return 1;
}

fn r_deriv(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    among_var = find_among_b(z, &A_2, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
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
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 3, &S_9);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 3, &S_10);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 4, &S_11);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            5 => {
                {
                    ret = slice_from_s(z, 5, &S_12);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            6 => {
                {
                    ret = slice_from_s(z, 4, &S_13);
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

fn r_verb_sfx(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 2) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((282896 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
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
                    ret = r_RV(z);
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
                break 'l1;
            }
            2 => {
                {
                    ret = r_R1(z);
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
                break 'l1;
            }
            _ => {}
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
    {
        v_1 = z.c;
        {
            ret = r_initial_morph(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_1;
    }
    {
        ret = r_mark_regions(z);
        if (ret < 0) {
            return ret;
        }
    }
    z.lb = z.c;
    z.c = z.l;
    {
        v_2 = (z.l - z.c);
        {
            ret = r_noun_sfx(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_2);
    }
    {
        v_3 = (z.l - z.c);
        {
            ret = r_deriv(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_3);
    }
    {
        v_4 = (z.l - z.c);
        {
            ret = r_verb_sfx(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_4);
    }
    z.c = z.lb;
    return 1;
}
