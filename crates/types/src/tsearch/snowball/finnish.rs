//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_finnish.c`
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
    pub b_ending_removed: i32,
    pub s_x: Vec<u8>,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 3] = [107, 115, 101];
static S_1: [u8; 3] = [107, 115, 105];
static S_2: [u8; 2] = [195, 164];
static S_3: [u8; 2] = [195, 182];
static S_4: [u8; 2] = [105, 101];
static S_5: [u8; 2] = [112, 111];
static S_6: [u8; 2] = [112, 111];
static S_0_0: [u8; 2] = [112, 97];
static S_0_1: [u8; 3] = [115, 116, 105];
static S_0_2: [u8; 4] = [107, 97, 97, 110];
static S_0_3: [u8; 3] = [104, 97, 110];
static S_0_4: [u8; 3] = [107, 105, 110];
static S_0_5: [u8; 4] = [104, 195, 164, 110];
static S_0_6: [u8; 6] = [107, 195, 164, 195, 164, 110];
static S_0_7: [u8; 2] = [107, 111];
static S_0_8: [u8; 3] = [112, 195, 164];
static S_0_9: [u8; 3] = [107, 195, 182];
static S_1_0: [u8; 3] = [108, 108, 97];
static S_1_1: [u8; 2] = [110, 97];
static S_1_2: [u8; 3] = [115, 115, 97];
static S_1_3: [u8; 2] = [116, 97];
static S_1_4: [u8; 3] = [108, 116, 97];
static S_1_5: [u8; 3] = [115, 116, 97];
static S_2_0: [u8; 4] = [108, 108, 195, 164];
static S_2_1: [u8; 3] = [110, 195, 164];
static S_2_2: [u8; 4] = [115, 115, 195, 164];
static S_2_3: [u8; 3] = [116, 195, 164];
static S_2_4: [u8; 4] = [108, 116, 195, 164];
static S_2_5: [u8; 4] = [115, 116, 195, 164];
static S_3_0: [u8; 3] = [108, 108, 101];
static S_3_1: [u8; 3] = [105, 110, 101];
static S_4_0: [u8; 3] = [110, 115, 97];
static S_4_1: [u8; 3] = [109, 109, 101];
static S_4_2: [u8; 3] = [110, 110, 101];
static S_4_3: [u8; 2] = [110, 105];
static S_4_4: [u8; 2] = [115, 105];
static S_4_5: [u8; 2] = [97, 110];
static S_4_6: [u8; 2] = [101, 110];
static S_4_7: [u8; 3] = [195, 164, 110];
static S_4_8: [u8; 4] = [110, 115, 195, 164];
static S_5_0: [u8; 2] = [97, 97];
static S_5_1: [u8; 2] = [101, 101];
static S_5_2: [u8; 2] = [105, 105];
static S_5_3: [u8; 2] = [111, 111];
static S_5_4: [u8; 2] = [117, 117];
static S_5_5: [u8; 4] = [195, 164, 195, 164];
static S_5_6: [u8; 4] = [195, 182, 195, 182];
static S_6_0: [u8; 1] = [97];
static S_6_1: [u8; 3] = [108, 108, 97];
static S_6_2: [u8; 2] = [110, 97];
static S_6_3: [u8; 3] = [115, 115, 97];
static S_6_4: [u8; 2] = [116, 97];
static S_6_5: [u8; 3] = [108, 116, 97];
static S_6_6: [u8; 3] = [115, 116, 97];
static S_6_7: [u8; 3] = [116, 116, 97];
static S_6_8: [u8; 3] = [108, 108, 101];
static S_6_9: [u8; 3] = [105, 110, 101];
static S_6_10: [u8; 3] = [107, 115, 105];
static S_6_11: [u8; 1] = [110];
static S_6_12: [u8; 3] = [104, 97, 110];
static S_6_13: [u8; 3] = [100, 101, 110];
static S_6_14: [u8; 4] = [115, 101, 101, 110];
static S_6_15: [u8; 3] = [104, 101, 110];
static S_6_16: [u8; 4] = [116, 116, 101, 110];
static S_6_17: [u8; 3] = [104, 105, 110];
static S_6_18: [u8; 4] = [115, 105, 105, 110];
static S_6_19: [u8; 3] = [104, 111, 110];
static S_6_20: [u8; 4] = [104, 195, 164, 110];
static S_6_21: [u8; 4] = [104, 195, 182, 110];
static S_6_22: [u8; 2] = [195, 164];
static S_6_23: [u8; 4] = [108, 108, 195, 164];
static S_6_24: [u8; 3] = [110, 195, 164];
static S_6_25: [u8; 4] = [115, 115, 195, 164];
static S_6_26: [u8; 3] = [116, 195, 164];
static S_6_27: [u8; 4] = [108, 116, 195, 164];
static S_6_28: [u8; 4] = [115, 116, 195, 164];
static S_6_29: [u8; 4] = [116, 116, 195, 164];
static S_7_0: [u8; 3] = [101, 106, 97];
static S_7_1: [u8; 3] = [109, 109, 97];
static S_7_2: [u8; 4] = [105, 109, 109, 97];
static S_7_3: [u8; 3] = [109, 112, 97];
static S_7_4: [u8; 4] = [105, 109, 112, 97];
static S_7_5: [u8; 3] = [109, 109, 105];
static S_7_6: [u8; 4] = [105, 109, 109, 105];
static S_7_7: [u8; 3] = [109, 112, 105];
static S_7_8: [u8; 4] = [105, 109, 112, 105];
static S_7_9: [u8; 4] = [101, 106, 195, 164];
static S_7_10: [u8; 4] = [109, 109, 195, 164];
static S_7_11: [u8; 5] = [105, 109, 109, 195, 164];
static S_7_12: [u8; 4] = [109, 112, 195, 164];
static S_7_13: [u8; 5] = [105, 109, 112, 195, 164];
static S_9_0: [u8; 3] = [109, 109, 97];
static S_9_1: [u8; 4] = [105, 109, 109, 97];
static G_AEI: [u8; 17] = [17, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8];
static G_C: [u8; 4] = [119, 223, 119, 1];
static G_V1: [u8; 19] = [17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 32];
static G_V2: [u8; 19] = [17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 32];
static G_PARTICLE_END: [u8; 19] = [17, 97, 24, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 32];
static A_0: [Among; 10] = [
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
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_5,
        substring_i: -2,
        result: -1,
        function: 0,
    },
];
static A_2: [Among; 6] = [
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
];
static A_3: [Among; 2] = [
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
];
static A_4: [Among; 9] = [
    Among {
        s: &S_4_0,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_1,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_2,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_3,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_4,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_5,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_4_6,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_4_7,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_4_8,
        substring_i: 0,
        result: 3,
        function: 0,
    },
];
static A_5: [Among; 7] = [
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
];
static A_6: [Among; 30] = [
    Among {
        s: &S_6_0,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_6_1,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_2,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_3,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_4,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_5,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_6,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_7,
        substring_i: -3,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_8,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_9,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_10,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_11,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_6_12,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_13,
        substring_i: -2,
        result: -1,
        function: 1,
    },
    Among {
        s: &S_6_14,
        substring_i: -3,
        result: -1,
        function: 2,
    },
    Among {
        s: &S_6_15,
        substring_i: -4,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_16,
        substring_i: -5,
        result: -1,
        function: 1,
    },
    Among {
        s: &S_6_17,
        substring_i: -6,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_6_18,
        substring_i: -7,
        result: -1,
        function: 1,
    },
    Among {
        s: &S_6_19,
        substring_i: -8,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_6_20,
        substring_i: -9,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_6_21,
        substring_i: -10,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_6_22,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_6_23,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_24,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_25,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_26,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_27,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_28,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_29,
        substring_i: -3,
        result: 2,
        function: 0,
    },
];
static A_7: [Among; 14] = [
    Among {
        s: &S_7_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_7_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_2,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_7_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_4,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_7_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_6,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_7_7,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_8,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_7_9,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_7_10,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_11,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_7_12,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_13,
        substring_i: -1,
        result: -1,
        function: 0,
    },
];
static A_9: [Among; 2] = [
    Among {
        s: &S_9_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_1,
        substring_i: -1,
        result: -1,
        function: 0,
    },
];

fn af_6(z: &mut Z) -> i32 {
    'l1: {
        match z.af {
            1 => {
                return r_VI(z);
            }
            2 => {
                return r_LONG(z);
            }
            _ => {}
        }
    }
    return (-1);
}

fn r_mark_regions(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.x.i_p1 = z.l;
    z.x.i_p2 = z.l;
    {
        ret = out_grouping_u(z, &G_V1, 97, 246, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    {
        ret = in_grouping_u(z, &G_V1, 97, 246, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    z.x.i_p1 = z.c;
    {
        ret = out_grouping_u(z, &G_V1, 97, 246, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    {
        ret = in_grouping_u(z, &G_V1, 97, 246, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    z.x.i_p2 = z.c;
    return 1;
}

fn r_R2(z: &mut Z) -> i32 {
    return ((z.x.i_p2 <= z.c) as i32);
}

fn r_particle_etc(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        among_var = find_among_b(z, &A_0, None);
        if !(among_var != 0) {
            z.lb = v_1;
            return 0;
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    'l1: {
        match among_var {
            1 => {
                if (in_grouping_b_u(z, &G_PARTICLE_END, 97, 246, 0) != 0) {
                    return 0;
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
                break 'l1;
            }
            _ => {}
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

fn r_possessive(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        among_var = find_among_b(z, &A_4, None);
        if !(among_var != 0) {
            z.lb = v_1;
            return 0;
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    'l1: {
        match among_var {
            1 => {
                {
                    v_2 = (z.l - z.c);
                    'lab0: {
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 107)) {
                            break 'lab0;
                        }
                        z.c -= 1;
                        return 0;
                    }
                    z.c = (z.l - v_2);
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
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                z.ket = z.c;
                if !(eq_s_b(z, 3, &S_0) != 0) {
                    return 0;
                }
                z.bra = z.c;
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
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                if (((z.c - 1) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 97)) {
                    return 0;
                }
                if !(find_among_b(z, &A_1, None) != 0) {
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
            5 => {
                if (((z.c - 2) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 164)) {
                    return 0;
                }
                if !(find_among_b(z, &A_2, None) != 0) {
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
            6 => {
                if (((z.c - 2) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 101)) {
                    return 0;
                }
                if !(find_among_b(z, &A_3, None) != 0) {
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

fn r_LONG(z: &mut Z) -> i32 {
    return ((find_among_b(z, &A_5, None) != 0) as i32);
}

fn r_VI(z: &mut Z) -> i32 {
    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 105)) {
        return 0;
    }
    z.c -= 1;
    return (!(in_grouping_b_u(z, &G_V2, 97, 246, 0) != 0) as i32);
}

fn r_case_ending(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        among_var = find_among_b(z, &A_6, Some(af_6 as Call));
        if !(among_var != 0) {
            z.lb = v_1;
            return 0;
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    'l1: {
        match among_var {
            1 => {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 97)) {
                    return 0;
                }
                z.c -= 1;
                break 'l1;
            }
            2 => {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 101)) {
                    return 0;
                }
                z.c -= 1;
                break 'l1;
            }
            3 => {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 105)) {
                    return 0;
                }
                z.c -= 1;
                break 'l1;
            }
            4 => {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 111)) {
                    return 0;
                }
                z.c -= 1;
                break 'l1;
            }
            5 => {
                if !(eq_s_b(z, 2, &S_2) != 0) {
                    return 0;
                }
                break 'l1;
            }
            6 => {
                if !(eq_s_b(z, 2, &S_3) != 0) {
                    return 0;
                }
                break 'l1;
            }
            7 => {
                {
                    v_2 = (z.l - z.c);
                    'lab0: {
                        {
                            v_3 = (z.l - z.c);
                            'l2: loop {
                                v_4 = (z.l - z.c);
                                'lab1: {
                                    {
                                        ret = r_LONG(z);
                                        if (ret == 0) {
                                            break 'lab1;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                z.c = (z.l - v_4);
                                if !(eq_s_b(z, 2, &S_4) != 0) {
                                    z.c = (z.l - v_2);
                                    break 'lab0;
                                }
                                break 'l2;
                            }
                            z.c = (z.l - v_3);
                            {
                                ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                                if (ret < 0) {
                                    z.c = (z.l - v_2);
                                    break 'lab0;
                                }
                                z.c = ret;
                            }
                        }
                        z.bra = z.c;
                    }
                }
                break 'l1;
            }
            8 => {
                if (in_grouping_b_u(z, &G_V1, 97, 246, 0) != 0) {
                    return 0;
                }
                if (in_grouping_b_u(z, &G_C, 98, 122, 0) != 0) {
                    return 0;
                }
                break 'l1;
            }
            _ => {}
        }
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    z.x.b_ending_removed = 1;
    return 1;
}

fn r_other_endings(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        if (z.c < z.x.i_p2) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p2;
        z.ket = z.c;
        among_var = find_among_b(z, &A_7, None);
        if !(among_var != 0) {
            z.lb = v_1;
            return 0;
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    'l1: {
        match among_var {
            1 => {
                {
                    v_2 = (z.l - z.c);
                    'lab0: {
                        if !(eq_s_b(z, 2, &S_5) != 0) {
                            break 'lab0;
                        }
                        return 0;
                    }
                    z.c = (z.l - v_2);
                }
                break 'l1;
            }
            _ => {}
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

fn r_i_plural(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        if ((z.c <= z.lb)
            || (((z.p[(z.c - 1) as usize] as i32) != 105)
                && ((z.p[(z.c - 1) as usize] as i32) != 106)))
        {
            z.lb = v_1;
            return 0;
        }
        z.c -= 1;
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

fn r_t_plural(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 116)) {
            z.lb = v_1;
            return 0;
        }
        z.c -= 1;
        z.bra = z.c;
        {
            v_2 = (z.l - z.c);
            if (in_grouping_b_u(z, &G_V1, 97, 246, 0) != 0) {
                z.lb = v_1;
                return 0;
            }
            z.c = (z.l - v_2);
        }
        {
            ret = slice_del(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.lb = v_1;
    }
    {
        if (z.c < z.x.i_p2) {
            return 0;
        }
        v_3 = z.lb;
        z.lb = z.x.i_p2;
        z.ket = z.c;
        if (((z.c - 2) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 97)) {
            z.lb = v_3;
            return 0;
        }
        among_var = find_among_b(z, &A_9, None);
        if !(among_var != 0) {
            z.lb = v_3;
            return 0;
        }
        z.bra = z.c;
        z.lb = v_3;
    }
    'l1: {
        match among_var {
            1 => {
                {
                    v_4 = (z.l - z.c);
                    'lab0: {
                        if !(eq_s_b(z, 2, &S_6) != 0) {
                            break 'lab0;
                        }
                        return 0;
                    }
                    z.c = (z.l - v_4);
                }
                break 'l1;
            }
            _ => {}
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

fn r_tidy(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        {
            v_2 = (z.l - z.c);
            'lab0: {
                {
                    v_3 = (z.l - z.c);
                    {
                        ret = r_LONG(z);
                        if (ret == 0) {
                            break 'lab0;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    z.c = (z.l - v_3);
                    z.ket = z.c;
                    {
                        ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                        if (ret < 0) {
                            break 'lab0;
                        }
                        z.c = ret;
                    }
                    z.bra = z.c;
                    {
                        ret = slice_del(z);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                }
            }
            z.c = (z.l - v_2);
        }
        {
            v_4 = (z.l - z.c);
            z.ket = z.c;
            'lab1: {
                if (in_grouping_b_u(z, &G_AEI, 97, 228, 0) != 0) {
                    break 'lab1;
                }
                z.bra = z.c;
                if (in_grouping_b_u(z, &G_C, 98, 122, 0) != 0) {
                    break 'lab1;
                }
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
            }
            z.c = (z.l - v_4);
        }
        {
            v_5 = (z.l - z.c);
            z.ket = z.c;
            'lab2: {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 106)) {
                    break 'lab2;
                }
                z.c -= 1;
                z.bra = z.c;
                'l1: loop {
                    v_6 = (z.l - z.c);
                    'lab3: {
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 111)) {
                            break 'lab3;
                        }
                        z.c -= 1;
                        break 'l1;
                    }
                    z.c = (z.l - v_6);
                    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 117)) {
                        break 'lab2;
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
            }
            z.c = (z.l - v_5);
        }
        {
            v_7 = (z.l - z.c);
            z.ket = z.c;
            'lab4: {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 111)) {
                    break 'lab4;
                }
                z.c -= 1;
                z.bra = z.c;
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 106)) {
                    break 'lab4;
                }
                z.c -= 1;
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
            }
            z.c = (z.l - v_7);
        }
        z.lb = v_1;
    }
    if (in_grouping_b_u(z, &G_V1, 97, 246, 1) < 0) {
        return 0;
    }
    z.ket = z.c;
    if (in_grouping_b_u(z, &G_C, 98, 122, 0) != 0) {
        return 0;
    }
    z.bra = z.c;
    {
        ret = {
            let mut t = std::mem::take(&mut z.x.s_x);
            let r = slice_to(z, &mut t);
            z.x.s_x = t;
            r
        };
        if (ret < 0) {
            return ret;
        }
    }
    if !({
        let t = z.x.s_x.clone();
        eq_s_b(z, t.len() as i32, &t)
    } != 0)
    {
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
    z.x.b_ending_removed = 0;
    z.lb = z.c;
    z.c = z.l;
    {
        v_2 = (z.l - z.c);
        {
            ret = r_particle_etc(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_2);
    }
    {
        v_3 = (z.l - z.c);
        {
            ret = r_possessive(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_3);
    }
    {
        v_4 = (z.l - z.c);
        {
            ret = r_case_ending(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_4);
    }
    {
        v_5 = (z.l - z.c);
        {
            ret = r_other_endings(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_5);
    }
    'l1: loop {
        'lab0: {
            if !(z.x.b_ending_removed != 0) {
                break 'lab0;
            }
            {
                v_6 = (z.l - z.c);
                {
                    ret = r_i_plural(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                z.c = (z.l - v_6);
            }
            break 'l1;
        }
        {
            v_7 = (z.l - z.c);
            {
                ret = r_t_plural(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_7);
        }
        break 'l1;
    }
    {
        v_8 = (z.l - z.c);
        {
            ret = r_tidy(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_8);
    }
    z.c = z.lb;
    return 1;
}
