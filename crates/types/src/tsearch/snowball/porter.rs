//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_porter.c`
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
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 2] = [115, 115];
static S_1: [u8; 1] = [105];
static S_2: [u8; 2] = [101, 101];
static S_3: [u8; 1] = [101];
static S_4: [u8; 1] = [101];
static S_5: [u8; 1] = [105];
static S_6: [u8; 4] = [116, 105, 111, 110];
static S_7: [u8; 4] = [101, 110, 99, 101];
static S_8: [u8; 4] = [97, 110, 99, 101];
static S_9: [u8; 4] = [97, 98, 108, 101];
static S_10: [u8; 3] = [101, 110, 116];
static S_11: [u8; 1] = [101];
static S_12: [u8; 3] = [105, 122, 101];
static S_13: [u8; 3] = [97, 116, 101];
static S_14: [u8; 2] = [97, 108];
static S_15: [u8; 3] = [102, 117, 108];
static S_16: [u8; 3] = [111, 117, 115];
static S_17: [u8; 3] = [105, 118, 101];
static S_18: [u8; 3] = [98, 108, 101];
static S_19: [u8; 2] = [97, 108];
static S_20: [u8; 2] = [105, 99];
static S_21: [u8; 1] = [89];
static S_22: [u8; 1] = [89];
static S_23: [u8; 1] = [121];
static S_0_0: [u8; 1] = [115];
static S_0_1: [u8; 3] = [105, 101, 115];
static S_0_2: [u8; 4] = [115, 115, 101, 115];
static S_0_3: [u8; 2] = [115, 115];
static S_1_1: [u8; 2] = [98, 98];
static S_1_2: [u8; 2] = [100, 100];
static S_1_3: [u8; 2] = [102, 102];
static S_1_4: [u8; 2] = [103, 103];
static S_1_5: [u8; 2] = [98, 108];
static S_1_6: [u8; 2] = [109, 109];
static S_1_7: [u8; 2] = [110, 110];
static S_1_8: [u8; 2] = [112, 112];
static S_1_9: [u8; 2] = [114, 114];
static S_1_10: [u8; 2] = [97, 116];
static S_1_11: [u8; 2] = [116, 116];
static S_1_12: [u8; 2] = [105, 122];
static S_2_0: [u8; 2] = [101, 100];
static S_2_1: [u8; 3] = [101, 101, 100];
static S_2_2: [u8; 3] = [105, 110, 103];
static S_3_0: [u8; 4] = [97, 110, 99, 105];
static S_3_1: [u8; 4] = [101, 110, 99, 105];
static S_3_2: [u8; 4] = [97, 98, 108, 105];
static S_3_3: [u8; 3] = [101, 108, 105];
static S_3_4: [u8; 4] = [97, 108, 108, 105];
static S_3_5: [u8; 5] = [111, 117, 115, 108, 105];
static S_3_6: [u8; 5] = [101, 110, 116, 108, 105];
static S_3_7: [u8; 5] = [97, 108, 105, 116, 105];
static S_3_8: [u8; 6] = [98, 105, 108, 105, 116, 105];
static S_3_9: [u8; 5] = [105, 118, 105, 116, 105];
static S_3_10: [u8; 6] = [116, 105, 111, 110, 97, 108];
static S_3_11: [u8; 7] = [97, 116, 105, 111, 110, 97, 108];
static S_3_12: [u8; 5] = [97, 108, 105, 115, 109];
static S_3_13: [u8; 5] = [97, 116, 105, 111, 110];
static S_3_14: [u8; 7] = [105, 122, 97, 116, 105, 111, 110];
static S_3_15: [u8; 4] = [105, 122, 101, 114];
static S_3_16: [u8; 4] = [97, 116, 111, 114];
static S_3_17: [u8; 7] = [105, 118, 101, 110, 101, 115, 115];
static S_3_18: [u8; 7] = [102, 117, 108, 110, 101, 115, 115];
static S_3_19: [u8; 7] = [111, 117, 115, 110, 101, 115, 115];
static S_4_0: [u8; 5] = [105, 99, 97, 116, 101];
static S_4_1: [u8; 5] = [97, 116, 105, 118, 101];
static S_4_2: [u8; 5] = [97, 108, 105, 122, 101];
static S_4_3: [u8; 5] = [105, 99, 105, 116, 105];
static S_4_4: [u8; 4] = [105, 99, 97, 108];
static S_4_5: [u8; 3] = [102, 117, 108];
static S_4_6: [u8; 4] = [110, 101, 115, 115];
static S_5_0: [u8; 2] = [105, 99];
static S_5_1: [u8; 4] = [97, 110, 99, 101];
static S_5_2: [u8; 4] = [101, 110, 99, 101];
static S_5_3: [u8; 4] = [97, 98, 108, 101];
static S_5_4: [u8; 4] = [105, 98, 108, 101];
static S_5_5: [u8; 3] = [97, 116, 101];
static S_5_6: [u8; 3] = [105, 118, 101];
static S_5_7: [u8; 3] = [105, 122, 101];
static S_5_8: [u8; 3] = [105, 116, 105];
static S_5_9: [u8; 2] = [97, 108];
static S_5_10: [u8; 3] = [105, 115, 109];
static S_5_11: [u8; 3] = [105, 111, 110];
static S_5_12: [u8; 2] = [101, 114];
static S_5_13: [u8; 3] = [111, 117, 115];
static S_5_14: [u8; 3] = [97, 110, 116];
static S_5_15: [u8; 3] = [101, 110, 116];
static S_5_16: [u8; 4] = [109, 101, 110, 116];
static S_5_17: [u8; 5] = [101, 109, 101, 110, 116];
static S_5_18: [u8; 2] = [111, 117];
static G_V: [u8; 4] = [17, 65, 16, 1];
static G_V_WXY: [u8; 5] = [1, 17, 65, 208, 1];
static A_0: [Among; 4] = [
    Among {
        s: &S_0_0,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: -1,
        result: 2,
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
        result: -1,
        function: 0,
    },
];
static A_1: [Among; 13] = [
    Among {
        s: &[],
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_1_1,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_2,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_3,
        substring_i: -3,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_4,
        substring_i: -4,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_5,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_6,
        substring_i: -6,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_7,
        substring_i: -7,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_8,
        substring_i: -8,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_9,
        substring_i: -9,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_10,
        substring_i: -10,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_11,
        substring_i: -11,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_12,
        substring_i: -12,
        result: 1,
        function: 0,
    },
];
static A_2: [Among; 3] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_1,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_2,
        substring_i: 0,
        result: 2,
        function: 0,
    },
];
static A_3: [Among; 20] = [
    Among {
        s: &S_3_0,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_3_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_3_2,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_3,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_3_4,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_3_5,
        substring_i: 0,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_3_6,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_3_7,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_3_8,
        substring_i: 0,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_3_9,
        substring_i: 0,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_3_10,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_11,
        substring_i: -1,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_3_12,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_3_13,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_3_14,
        substring_i: -1,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_3_15,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_3_16,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_3_17,
        substring_i: 0,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_3_18,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_3_19,
        substring_i: 0,
        result: 11,
        function: 0,
    },
];
static A_4: [Among; 7] = [
    Among {
        s: &S_4_0,
        substring_i: 0,
        result: 2,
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
        result: 1,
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
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_5,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_6,
        substring_i: 0,
        result: 3,
        function: 0,
    },
];
static A_5: [Among; 19] = [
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_7,
        substring_i: 0,
        result: 1,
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
        result: 1,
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
        result: 1,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_17,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_18,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];

fn r_shortv(z: &mut Z) -> i32 {
    if (out_grouping_b_u(z, &G_V_WXY, 89, 121, 0) != 0) {
        return 0;
    }
    if (in_grouping_b_u(z, &G_V, 97, 121, 0) != 0) {
        return 0;
    }
    return (!(out_grouping_b_u(z, &G_V, 97, 121, 0) != 0) as i32);
}

fn r_R1(z: &mut Z) -> i32 {
    return ((z.x.i_p1 <= z.c) as i32);
}

fn r_R2(z: &mut Z) -> i32 {
    return ((z.x.i_p2 <= z.c) as i32);
}

fn r_Step_1a(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 115)) {
        return 0;
    }
    among_var = find_among_b(z, &A_0, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                {
                    ret = slice_from_s(z, 2, &S_0);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 1, &S_1);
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
    return 1;
}

fn r_Step_1b(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut saved_c: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    z.ket = z.c;
    if (((z.c - 1) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 100) && ((z.p[(z.c - 1) as usize] as i32) != 103)))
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
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 2, &S_2);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    v_1 = (z.l - z.c);
                    {
                        ret = out_grouping_b_u(z, &G_V, 97, 121, 1);
                        if (ret < 0) {
                            return 0;
                        }
                        z.c -= ret;
                    }
                    z.c = (z.l - v_1);
                }
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                {
                    v_2 = (z.l - z.c);
                    if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                        || !(((68514004 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
                    {
                        among_var = 3;
                    } else {
                        among_var = find_among_b(z, &A_1, None);
                    }
                    z.c = (z.l - v_2);
                }
                'l2: {
                    match among_var {
                        1 => {
                            {
                                saved_c = z.c;
                                ret = {
                                    let (a, b) = (z.c, z.c);
                                    insert_s(z, a, b, 1, &S_3)
                                };
                                z.c = saved_c;
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        2 => {
                            z.ket = z.c;
                            {
                                ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                                if (ret < 0) {
                                    return 0;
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
                            break 'l2;
                        }
                        3 => {
                            if (z.c != z.x.i_p1) {
                                return 0;
                            }
                            {
                                v_3 = (z.l - z.c);
                                {
                                    ret = r_shortv(z);
                                    if (ret <= 0) {
                                        return ret;
                                    }
                                }
                                z.c = (z.l - v_3);
                            }
                            {
                                saved_c = z.c;
                                ret = {
                                    let (a, b) = (z.c, z.c);
                                    insert_s(z, a, b, 1, &S_4)
                                };
                                z.c = saved_c;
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
            _ => {}
        }
    }
    return 1;
}

fn r_Step_1c(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.ket = z.c;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 121)) {
                break 'lab0;
            }
            z.c -= 1;
            break 'l1;
        }
        z.c = (z.l - v_1);
        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 89)) {
            return 0;
        }
        z.c -= 1;
        break 'l1;
    }
    z.bra = z.c;
    {
        ret = out_grouping_b_u(z, &G_V, 97, 121, 1);
        if (ret < 0) {
            return 0;
        }
        z.c -= ret;
    }
    {
        ret = slice_from_s(z, 1, &S_5);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_Step_2(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 2) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((815616 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_3, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    {
        ret = r_R1(z);
        if (ret <= 0) {
            return ret;
        }
    }
    'l1: {
        match among_var {
            1 => {
                {
                    ret = slice_from_s(z, 4, &S_6);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 4, &S_7);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 4, &S_8);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 4, &S_9);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            5 => {
                {
                    ret = slice_from_s(z, 3, &S_10);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            6 => {
                {
                    ret = slice_from_s(z, 1, &S_11);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            7 => {
                {
                    ret = slice_from_s(z, 3, &S_12);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            8 => {
                {
                    ret = slice_from_s(z, 3, &S_13);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            9 => {
                {
                    ret = slice_from_s(z, 2, &S_14);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            10 => {
                {
                    ret = slice_from_s(z, 3, &S_15);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            11 => {
                {
                    ret = slice_from_s(z, 3, &S_16);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            12 => {
                {
                    ret = slice_from_s(z, 3, &S_17);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            13 => {
                {
                    ret = slice_from_s(z, 3, &S_18);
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

fn r_Step_3(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 2) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((528928 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_4, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    {
        ret = r_R1(z);
        if (ret <= 0) {
            return ret;
        }
    }
    'l1: {
        match among_var {
            1 => {
                {
                    ret = slice_from_s(z, 2, &S_19);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 2, &S_20);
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
    return 1;
}

fn r_Step_4(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((3961384 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_5, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    {
        ret = r_R2(z);
        if (ret <= 0) {
            return ret;
        }
    }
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
                'l2: loop {
                    v_1 = (z.l - z.c);
                    'lab0: {
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 115)) {
                            break 'lab0;
                        }
                        z.c -= 1;
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 116)) {
                        return 0;
                    }
                    z.c -= 1;
                    break 'l2;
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

fn r_Step_5a(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.ket = z.c;
    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 101)) {
        return 0;
    }
    z.c -= 1;
    z.bra = z.c;
    'l1: loop {
        'lab0: {
            {
                ret = r_R2(z);
                if (ret == 0) {
                    break 'lab0;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            break 'l1;
        }
        {
            ret = r_R1(z);
            if (ret <= 0) {
                return ret;
            }
        }
        {
            v_1 = (z.l - z.c);
            'lab1: {
                {
                    ret = r_shortv(z);
                    if (ret == 0) {
                        break 'lab1;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                return 0;
            }
            z.c = (z.l - v_1);
        }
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

fn r_Step_5b(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 108)) {
        return 0;
    }
    z.c -= 1;
    z.bra = z.c;
    {
        ret = r_R2(z);
        if (ret <= 0) {
            return ret;
        }
    }
    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 108)) {
        return 0;
    }
    z.c -= 1;
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

pub fn stem(z: &mut Z) -> i32 {
    let mut b_Y_found: i32 = 0;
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
    b_Y_found = 0;
    {
        v_1 = z.c;
        z.bra = z.c;
        'lab0: {
            if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 121)) {
                break 'lab0;
            }
            z.c += 1;
            z.ket = z.c;
            {
                ret = slice_from_s(z, 1, &S_21);
                if (ret < 0) {
                    return ret;
                }
            }
            b_Y_found = 1;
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
                    'lab3: {
                        if (in_grouping_u(z, &G_V, 97, 121, 0) != 0) {
                            break 'lab3;
                        }
                        z.bra = z.c;
                        if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 121)) {
                            break 'lab3;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        z.c = v_4;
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
                }
                {
                    ret = slice_from_s(z, 1, &S_22);
                    if (ret < 0) {
                        return ret;
                    }
                }
                b_Y_found = 1;
                continue 'l1;
            }
            z.c = v_3;
            break 'l1;
        }
        z.c = v_2;
    }
    z.x.i_p1 = z.l;
    z.x.i_p2 = z.l;
    {
        v_5 = z.c;
        'lab4: {
            {
                ret = out_grouping_u(z, &G_V, 97, 121, 1);
                if (ret < 0) {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 97, 121, 1);
                if (ret < 0) {
                    break 'lab4;
                }
                z.c += ret;
            }
            z.x.i_p1 = z.c;
            {
                ret = out_grouping_u(z, &G_V, 97, 121, 1);
                if (ret < 0) {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 97, 121, 1);
                if (ret < 0) {
                    break 'lab4;
                }
                z.c += ret;
            }
            z.x.i_p2 = z.c;
        }
        z.c = v_5;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        v_6 = (z.l - z.c);
        {
            ret = r_Step_1a(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_6);
    }
    {
        v_7 = (z.l - z.c);
        {
            ret = r_Step_1b(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_7);
    }
    {
        v_8 = (z.l - z.c);
        {
            ret = r_Step_1c(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_8);
    }
    {
        v_9 = (z.l - z.c);
        {
            ret = r_Step_2(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_9);
    }
    {
        v_10 = (z.l - z.c);
        {
            ret = r_Step_3(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_10);
    }
    {
        v_11 = (z.l - z.c);
        {
            ret = r_Step_4(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_11);
    }
    {
        v_12 = (z.l - z.c);
        {
            ret = r_Step_5a(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_12);
    }
    {
        v_13 = (z.l - z.c);
        {
            ret = r_Step_5b(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_13);
    }
    z.c = z.lb;
    {
        v_14 = z.c;
        'lab5: {
            if !(b_Y_found != 0) {
                break 'lab5;
            }
            'l3: loop {
                v_15 = z.c;
                'lab6: {
                    'l4: loop {
                        v_16 = z.c;
                        z.bra = z.c;
                        'lab7: {
                            if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 89)) {
                                break 'lab7;
                            }
                            z.c += 1;
                            z.ket = z.c;
                            z.c = v_16;
                            break 'l4;
                        }
                        z.c = v_16;
                        {
                            ret = skip_utf8(&z.p, z.c, z.l, 1);
                            if (ret < 0) {
                                break 'lab6;
                            }
                            z.c = ret;
                        }
                    }
                    {
                        ret = slice_from_s(z, 1, &S_23);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    continue 'l3;
                }
                z.c = v_15;
                break 'l3;
            }
        }
        z.c = v_14;
    }
    return 1;
}
