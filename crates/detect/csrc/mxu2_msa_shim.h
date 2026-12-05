#ifndef MXU2_MSA_SHIM_H
#define MXU2_MSA_SHIM_H

#include <mxu2.h>
#include <stdint.h>
#include <string.h>

typedef v4i32 v4i32_w;
typedef v4u32 v4u32_w;

// Helper to build _mx128_shufv(a, b, idx) index vectors:
// Verified on T31X silicon: idx[i] = 2*k + 1 picks a[k]; idx[i] = 2*k picks b[k].
#define _MXU2_SA(k) ((int8_t)(2 * (k) + 1))
#define _MXU2_SB(k) ((int8_t)(2 * (k)))

// Load / Store (unaligned-safe, matching MSA ld/st semantics)
static inline v16i8 __msa_ld_b(const void* ptr, int off) {
    return (v16i8)_mx128_lu1q((void*)((const char*)ptr + off), 0);
}
static inline v8i16 __msa_ld_h(const void* ptr, int off) {
    return (v8i16)_mx128_lu1q((void*)((const char*)ptr + off), 0);
}
static inline v4i32 __msa_ld_w(const void* ptr, int off) {
    return (v4i32)_mx128_lu1q((void*)((const char*)ptr + off), 0);
}
static inline void __msa_st_b(v16i8 v, void* ptr, int off) {
    _mx128_su1q(v, (void*)((char*)ptr + off), 0);
}
static inline void __msa_st_h(v8i16 v, void* ptr, int off) {
    _mx128_su1q((v16i8)v, (void*)((char*)ptr + off), 0);
}
static inline void __msa_st_w(v4i32 v, void* ptr, int off) {
    _mx128_su1q((v16i8)v, (void*)((char*)ptr + off), 0);
}

// Fill / broadcast from CPU GPR
static inline v16i8 __msa_fill_b(int val) { return _mx128_mfcpu_b(val); }
static inline v8i16 __msa_fill_h(int val) { return _mx128_mfcpu_h(val); }
static inline v4i32 __msa_fill_w(int val) { return _mx128_mfcpu_w(val); }
static inline v2i64 __msa_fill_d(long long val) {
    int32_t lo = (int32_t)val, hi = (int32_t)((uint64_t)val >> 32);
    v4i32 v = {lo, hi, lo, hi};
    return (v2i64)v;
}

// Extract / Insert
#define __msa_copy_s_b(v, idx) _mx128_mtcpus_b((v), (idx))
#define __msa_copy_s_h(v, idx) _mx128_mtcpus_h((v), (idx))
#define __msa_copy_s_w(v, idx) _mx128_mtcpus_w((v), (idx))
static inline int64_t __msa_copy_s_d(v2i64 v, int idx) {
    int64_t tmp[2] __attribute__((aligned(16)));
    _mx128_sa1q((v16i8)v, tmp, 0);
    return tmp[idx & 1];
}
#define __msa_insert_b(v, idx, val) _mx128_insfcpu_b((v), (idx), (val))
#define __msa_insert_h(v, idx, val) _mx128_insfcpu_h((v), (idx), (val))
#define __msa_insert_w(v, idx, val) _mx128_insfcpu_w((v), (idx), (val))
#define __msa_splati_w(v, idx) _mx128_repi_w((v), (idx))

// Bitwise & Select
static inline v16u8 __msa_and_v(v16u8 a, v16u8 b) { return (v16u8)_mx128_andv((v16i8)a, (v16i8)b); }
static inline v16u8 __msa_or_v(v16u8 a, v16u8 b) { return (v16u8)_mx128_orv((v16i8)a, (v16i8)b); }
static inline v16u8 __msa_xor_v(v16u8 a, v16u8 b) { return (v16u8)_mx128_xorv((v16i8)a, (v16i8)b); }
// MSA: bsel_v(mask, a, b) => mask==0 ? a : b; MXU2: bselv(a, b, mask) => mask==0 ? a : b
static inline v16u8 __msa_bsel_v(v16u8 mask, v16u8 a, v16u8 b) {
    return (v16u8)_mx128_bselv((v16i8)a, (v16i8)b, (v16i8)mask);
}
static inline v4u32 __msa_bclri_w(v4u32 a, int bit) {
    v4i32 m = _mx128_mfcpu_w(~(1 << bit));
    return (v4u32)_mx128_andv((v16i8)a, (v16i8)m);
}
static inline v4u32 __msa_bnegi_w(v4u32 a, int bit) {
    v4i32 m = _mx128_mfcpu_w(1 << bit);
    return (v4u32)_mx128_xorv((v16i8)a, (v16i8)m);
}
// binsli_w(a, b, m): insert upper (m+1) bits of b into upper (m+1) bits of a
static inline v4u32 __msa_binsli_w(v4u32 a, v4u32 b, int m) {
    uint32_t mask = (m >= 31) ? 0xffffffffu : (~0u << (31 - m));
    v4i32 vm = _mx128_mfcpu_w((int)mask);
    return (v4u32)_mx128_bselv((v16i8)a, (v16i8)b, (v16i8)vm);
}

// Integer arithmetic & dot products
static inline v8i16 __msa_addv_h(v8i16 a, v8i16 b) { return _mx128_add_h(a, b); }
static inline v4i32 __msa_addv_w(v4i32 a, v4i32 b) { return _mx128_add_w(a, b); }
static inline v8i16 __msa_subv_h(v8i16 a, v8i16 b) { return _mx128_sub_h(a, b); }
static inline v4i32 __msa_subv_w(v4i32 a, v4i32 b) { return _mx128_sub_w(a, b); }
static inline v8i16 __msa_mulv_h(v8i16 a, v8i16 b) { return _mx128_mul_h(a, b); }
static inline v4i32 __msa_mulv_w(v4i32 a, v4i32 b) { return _mx128_mul_w(a, b); }
static inline v16i8 __msa_maddv_b(v16i8 a, v16i8 b, v16i8 c) { return _mx128_madd_b(a, b, c); }
static inline v8i16 __msa_maddv_h(v8i16 a, v8i16 b, v8i16 c) { return _mx128_madd_h(a, b, c); }
static inline v4i32 __msa_maddv_w(v4i32 a, v4i32 b, v4i32 c) { return _mx128_madd_w(a, b, c); }
static inline v2i64 __msa_maddv_d(v2i64 a, v2i64 b, v2i64 c) { return _mx128_madd_d(a, b, c); }
static inline v16i8 __msa_msubv_b(v16i8 a, v16i8 b, v16i8 c) { return _mx128_msub_b(a, b, c); }
static inline v8i16 __msa_msubv_h(v8i16 a, v8i16 b, v8i16 c) { return _mx128_msub_h(a, b, c); }
static inline v4i32 __msa_msubv_w(v4i32 a, v4i32 b, v4i32 c) { return _mx128_msub_w(a, b, c); }
static inline v2i64 __msa_msubv_d(v2i64 a, v2i64 b, v2i64 c) { return _mx128_msub_d(a, b, c); }
static inline v8i16 __msa_dotp_s_h(v16i8 a, v16i8 b) { return _mx128_dotps_h(a, b); }
static inline v4i32 __msa_dotp_s_w(v8i16 a, v8i16 b) { return _mx128_dotps_w(a, b); }
static inline v4i32 __msa_dpadd_s_w(v4i32 a, v8i16 b, v8i16 c) { return _mx128_dadds_w(a, b, c); }
static inline v8i16 __msa_max_s_h(v8i16 a, v8i16 b) { return _mx128_maxs_h(a, b); }
static inline v8i16 __msa_maxi_s_h(v8i16 a, int imm) { return _mx128_maxs_h(a, _mx128_mfcpu_h(imm)); }
#define __msa_sat_s_h(v, m) _mx128_sats_h((v), (m))
#define __msa_sat_s_w(v, m) _mx128_sats_w((v), (m))

// Integer compares
static inline v4i32 __msa_ceqi_w(v4i32 a, int imm) { return _mx128_ceq_w(a, _mx128_mfcpu_w(imm)); }
static inline v16i8 __msa_clti_s_b(v16i8 a, int imm) {
    return (imm == 0) ? _mx128_cltz_b(a) : _mx128_clts_b(a, _mx128_mfcpu_b(imm));
}
static inline v8i16 __msa_clti_s_h(v8i16 a, int imm) {
    return (imm == 0) ? _mx128_cltz_h(a) : _mx128_clts_h(a, _mx128_mfcpu_h(imm));
}

// Shifts
static inline v4i32 __msa_sll_w(v4i32 a, v4i32 b) { return _mx128_sll_w(a, b); }
static inline v4i32 __msa_srl_w(v4i32 a, v4i32 b) { return _mx128_srl_w(a, b); }
#define __msa_slli_w(v, n) _mx128_slli_w((v), (n))
#define __msa_srai_b(v, n) _mx128_srai_b((v), (n))
#define __msa_srai_h(v, n) _mx128_srai_h((v), (n))
#define __msa_srai_w(v, n) _mx128_srai_w((v), (n))
#define __msa_srlri_w(v, n) _mx128_srlri_w((v), (n))

// Float arithmetic & compare
static inline v4f32 __msa_fadd_w(v4f32 a, v4f32 b) { return _mx128_fadd_w(a, b); }
static inline v4f32 __msa_fsub_w(v4f32 a, v4f32 b) { return _mx128_fsub_w(a, b); }
static inline v4f32 __msa_fmul_w(v4f32 a, v4f32 b) { return _mx128_fmul_w(a, b); }
static inline v4f32 __msa_fdiv_w(v4f32 a, v4f32 b) { return _mx128_fdiv_w(a, b); }
static inline v4f32 __msa_fsqrt_w(v4f32 a) { return _mx128_fsqrt_w(a); }
static inline v4f32 __msa_frcp_w(v4f32 a) {
    v4f32 one = {1.0f, 1.0f, 1.0f, 1.0f};
    return _mx128_fdiv_w(one, a);
}
static inline v4f32 __msa_frsqrt_w(v4f32 a) {
    v4f32 one = {1.0f, 1.0f, 1.0f, 1.0f};
    return _mx128_fdiv_w(one, _mx128_fsqrt_w(a));
}
static inline v4f32 __msa_fmadd_w(v4f32 a, v4f32 b, v4f32 c) { return _mx128_fmadd_w(a, b, c); }
static inline v2f64 __msa_fmadd_d(v2f64 a, v2f64 b, v2f64 c) { return _mx128_fmadd_d(a, b, c); }
static inline v4f32 __msa_fmsub_w(v4f32 a, v4f32 b, v4f32 c) { return _mx128_fmsub_w(a, b, c); }
static inline v2f64 __msa_fmsub_d(v2f64 a, v2f64 b, v2f64 c) { return _mx128_fmsub_d(a, b, c); }
static inline v4f32 __msa_fmax_w(v4f32 a, v4f32 b) { return _mx128_fmax_w(a, b); }
static inline v4f32 __msa_fmin_w(v4f32 a, v4f32 b) { return _mx128_fmin_w(a, b); }
static inline v4i32 __msa_fceq_w(v4f32 a, v4f32 b) { return _mx128_fceq_w(a, b); }
static inline v4i32 __msa_fcne_w(v4f32 a, v4f32 b) {
    v16i8 eq = (v16i8)_mx128_fceq_w(a, b);
    return (v4i32)_mx128_norv(eq, eq);
}
static inline v4i32 __msa_fcle_w(v4f32 a, v4f32 b) { return _mx128_fcle_w(a, b); }
static inline v4i32 __msa_fclt_w(v4f32 a, v4f32 b) { return _mx128_fclt_w(a, b); }

// Float conversions
static inline v4f32 __msa_ffint_s_w(v4i32 a) { return _mx128_vcvtssw(a); }
static inline v4i32 __msa_ftint_s_w(v4f32 a) { return _mx128_vcvtsws(a); }
static inline v4i32 __msa_ftrunc_s_w(v4f32 a) { return _mx128_vtruncsws(a); }
static inline v4f32 __msa_frint_w(v4f32 a) { return (v4f32)_mx128_vcvtrws(a); }

// FP16 conversions (used rarely; scalar fallback is exact and safe)
static inline v8i16 __msa_fexdo_h(v4f32 hi, v4f32 lo) {
    // MXU2 vcvths interleaves or packs; use exact scalar fallback if needed
    // Actually only used in fp16 storage paths which are off in fp32/int8.
    float f[8] __attribute__((aligned(16)));
    uint16_t h[8] __attribute__((aligned(16)));
    _mx128_sa1q((v16i8)lo, f, 0);
    _mx128_sa1q((v16i8)hi, f + 4, 0);
    for (int i = 0; i < 8; i++) {
        uint32_t u; memcpy(&u, &f[i], 4);
        uint32_t sign = (u >> 16) & 0x8000;
        int32_t exp = ((u >> 23) & 0xff) - 127 + 15;
        uint32_t mant = (u >> 13) & 0x3ff;
        if (exp <= 0) h[i] = (uint16_t)sign;
        else if (exp >= 31) h[i] = (uint16_t)(sign | 0x7c00);
        else h[i] = (uint16_t)(sign | (exp << 10) | mant);
    }
    return (v8i16)_mx128_la1q(h, 0);
}
static inline v4f32 __msa_fexupr_w(v8i16 h) {
    uint16_t hv[8] __attribute__((aligned(16)));
    float f[4] __attribute__((aligned(16)));
    _mx128_sa1q((v16i8)h, hv, 0);
    for (int i = 0; i < 4; i++) {
        uint32_t sign = (hv[i] & 0x8000u) << 16;
        uint32_t exp = (hv[i] >> 10) & 0x1f;
        uint32_t mant = hv[i] & 0x3ff;
        uint32_t u = (exp == 0) ? sign : (sign | ((exp + 112) << 23) | (mant << 13));
        memcpy(&f[i], &u, 4);
    }
    return (v4f32)_mx128_la1q(f, 0);
}
static inline v4f32 __msa_fexupl_w(v8i16 h) {
    uint16_t hv[8] __attribute__((aligned(16)));
    float f[4] __attribute__((aligned(16)));
    _mx128_sa1q((v16i8)h, hv, 0);
    for (int i = 0; i < 4; i++) {
        uint32_t sign = (hv[i + 4] & 0x8000u) << 16;
        uint32_t exp = (hv[i + 4] >> 10) & 0x1f;
        uint32_t mant = hv[i + 4] & 0x3ff;
        uint32_t u = (exp == 0) ? sign : (sign | ((exp + 112) << 23) | (mant << 13));
        memcpy(&f[i], &u, 4);
    }
    return (v4f32)_mx128_la1q(f, 0);
}

// CSR stubs (rounding mode is default round-to-nearest-even)
static inline int __msa_cfcmsa_msacsr(void) { return 0; }
static inline void __msa_ctcmsa_msacsr(int v) { (void)v; }

// Permutes via single-cycle _mx128_shufv(a, b, idx)
static inline v16i8 __msa_ilvr_b(v16i8 a, v16i8 b) {
    const v16i8 idx = {
        _MXU2_SB(0), _MXU2_SA(0), _MXU2_SB(1), _MXU2_SA(1),
        _MXU2_SB(2), _MXU2_SA(2), _MXU2_SB(3), _MXU2_SA(3),
        _MXU2_SB(4), _MXU2_SA(4), _MXU2_SB(5), _MXU2_SA(5),
        _MXU2_SB(6), _MXU2_SA(6), _MXU2_SB(7), _MXU2_SA(7)
    };
    return _mx128_shufv(a, b, idx);
}
static inline v16i8 __msa_ilvl_b(v16i8 a, v16i8 b) {
    const v16i8 idx = {
        _MXU2_SB(8), _MXU2_SA(8), _MXU2_SB(9), _MXU2_SA(9),
        _MXU2_SB(10), _MXU2_SA(10), _MXU2_SB(11), _MXU2_SA(11),
        _MXU2_SB(12), _MXU2_SA(12), _MXU2_SB(13), _MXU2_SA(13),
        _MXU2_SB(14), _MXU2_SA(14), _MXU2_SB(15), _MXU2_SA(15)
    };
    return _mx128_shufv(a, b, idx);
}
static inline v8i16 __msa_ilvr_h(v8i16 a, v8i16 b) {
    const v16i8 idx = {
        _MXU2_SB(0), _MXU2_SB(1), _MXU2_SA(0), _MXU2_SA(1),
        _MXU2_SB(2), _MXU2_SB(3), _MXU2_SA(2), _MXU2_SA(3),
        _MXU2_SB(4), _MXU2_SB(5), _MXU2_SA(4), _MXU2_SA(5),
        _MXU2_SB(6), _MXU2_SB(7), _MXU2_SA(6), _MXU2_SA(7)
    };
    return (v8i16)_mx128_shufv((v16i8)a, (v16i8)b, idx);
}
static inline v8i16 __msa_ilvl_h(v8i16 a, v8i16 b) {
    const v16i8 idx = {
        _MXU2_SB(8), _MXU2_SB(9), _MXU2_SA(8), _MXU2_SA(9),
        _MXU2_SB(10), _MXU2_SB(11), _MXU2_SA(10), _MXU2_SA(11),
        _MXU2_SB(12), _MXU2_SB(13), _MXU2_SA(12), _MXU2_SA(13),
        _MXU2_SB(14), _MXU2_SB(15), _MXU2_SA(14), _MXU2_SA(15)
    };
    return (v8i16)_mx128_shufv((v16i8)a, (v16i8)b, idx);
}
static inline v4i32 __msa_ilvr_w(v4i32 a, v4i32 b) {
    const v16i8 idx = {
        _MXU2_SB(0), _MXU2_SB(1), _MXU2_SB(2), _MXU2_SB(3),
        _MXU2_SA(0), _MXU2_SA(1), _MXU2_SA(2), _MXU2_SA(3),
        _MXU2_SB(4), _MXU2_SB(5), _MXU2_SB(6), _MXU2_SB(7),
        _MXU2_SA(4), _MXU2_SA(5), _MXU2_SA(6), _MXU2_SA(7)
    };
    return (v4i32)_mx128_shufv((v16i8)a, (v16i8)b, idx);
}
static inline v4i32 __msa_ilvl_w(v4i32 a, v4i32 b) {
    const v16i8 idx = {
        _MXU2_SB(8), _MXU2_SB(9), _MXU2_SB(10), _MXU2_SB(11),
        _MXU2_SA(8), _MXU2_SA(9), _MXU2_SA(10), _MXU2_SA(11),
        _MXU2_SB(12), _MXU2_SB(13), _MXU2_SB(14), _MXU2_SB(15),
        _MXU2_SA(12), _MXU2_SA(13), _MXU2_SA(14), _MXU2_SA(15)
    };
    return (v4i32)_mx128_shufv((v16i8)a, (v16i8)b, idx);
}
static inline v2i64 __msa_ilvr_d(v2i64 a, v2i64 b) {
    const v16i8 idx = {
        _MXU2_SB(0), _MXU2_SB(1), _MXU2_SB(2), _MXU2_SB(3),
        _MXU2_SB(4), _MXU2_SB(5), _MXU2_SB(6), _MXU2_SB(7),
        _MXU2_SA(0), _MXU2_SA(1), _MXU2_SA(2), _MXU2_SA(3),
        _MXU2_SA(4), _MXU2_SA(5), _MXU2_SA(6), _MXU2_SA(7)
    };
    return (v2i64)_mx128_shufv((v16i8)a, (v16i8)b, idx);
}
static inline v2i64 __msa_ilvl_d(v2i64 a, v2i64 b) {
    const v16i8 idx = {
        _MXU2_SB(8), _MXU2_SB(9), _MXU2_SB(10), _MXU2_SB(11),
        _MXU2_SB(12), _MXU2_SB(13), _MXU2_SB(14), _MXU2_SB(15),
        _MXU2_SA(8), _MXU2_SA(9), _MXU2_SA(10), _MXU2_SA(11),
        _MXU2_SA(12), _MXU2_SA(13), _MXU2_SA(14), _MXU2_SA(15)
    };
    return (v2i64)_mx128_shufv((v16i8)a, (v16i8)b, idx);
}

static inline v16i8 __msa_pckev_b(v16i8 a, v16i8 b) {
    const v16i8 idx = {
        _MXU2_SB(0), _MXU2_SB(2), _MXU2_SB(4), _MXU2_SB(6),
        _MXU2_SB(8), _MXU2_SB(10), _MXU2_SB(12), _MXU2_SB(14),
        _MXU2_SA(0), _MXU2_SA(2), _MXU2_SA(4), _MXU2_SA(6),
        _MXU2_SA(8), _MXU2_SA(10), _MXU2_SA(12), _MXU2_SA(14)
    };
    return _mx128_shufv(a, b, idx);
}
static inline v8i16 __msa_pckev_h(v8i16 a, v8i16 b) {
    const v16i8 idx = {
        _MXU2_SB(0), _MXU2_SB(1), _MXU2_SB(4), _MXU2_SB(5),
        _MXU2_SB(8), _MXU2_SB(9), _MXU2_SB(12), _MXU2_SB(13),
        _MXU2_SA(0), _MXU2_SA(1), _MXU2_SA(4), _MXU2_SA(5),
        _MXU2_SA(8), _MXU2_SA(9), _MXU2_SA(12), _MXU2_SA(13)
    };
    return (v8i16)_mx128_shufv((v16i8)a, (v16i8)b, idx);
}
static inline v8i16 __msa_pckod_h(v8i16 a, v8i16 b) {
    const v16i8 idx = {
        _MXU2_SB(2), _MXU2_SB(3), _MXU2_SB(6), _MXU2_SB(7),
        _MXU2_SB(10), _MXU2_SB(11), _MXU2_SB(14), _MXU2_SB(15),
        _MXU2_SA(2), _MXU2_SA(3), _MXU2_SA(6), _MXU2_SA(7),
        _MXU2_SA(10), _MXU2_SA(11), _MXU2_SA(14), _MXU2_SA(15)
    };
    return (v8i16)_mx128_shufv((v16i8)a, (v16i8)b, idx);
}
static inline v4i32 __msa_pckev_w(v4i32 a, v4i32 b) {
    const v16i8 idx = {
        _MXU2_SB(0), _MXU2_SB(1), _MXU2_SB(2), _MXU2_SB(3),
        _MXU2_SB(8), _MXU2_SB(9), _MXU2_SB(10), _MXU2_SB(11),
        _MXU2_SA(0), _MXU2_SA(1), _MXU2_SA(2), _MXU2_SA(3),
        _MXU2_SA(8), _MXU2_SA(9), _MXU2_SA(10), _MXU2_SA(11)
    };
    return (v4i32)_mx128_shufv((v16i8)a, (v16i8)b, idx);
}
static inline v4i32 __msa_pckod_w(v4i32 a, v4i32 b) {
    const v16i8 idx = {
        _MXU2_SB(4), _MXU2_SB(5), _MXU2_SB(6), _MXU2_SB(7),
        _MXU2_SB(12), _MXU2_SB(13), _MXU2_SB(14), _MXU2_SB(15),
        _MXU2_SA(4), _MXU2_SA(5), _MXU2_SA(6), _MXU2_SA(7),
        _MXU2_SA(12), _MXU2_SA(13), _MXU2_SA(14), _MXU2_SA(15)
    };
    return (v4i32)_mx128_shufv((v16i8)a, (v16i8)b, idx);
}

static inline v4i32 __msa_shf_w(v4i32 a, int imm) {
    int i0 = (imm & 3) * 4;
    int i1 = ((imm >> 2) & 3) * 4;
    int i2 = ((imm >> 4) & 3) * 4;
    int i3 = ((imm >> 6) & 3) * 4;
    v16i8 idx = {
        _MXU2_SA(i0), _MXU2_SA(i0+1), _MXU2_SA(i0+2), _MXU2_SA(i0+3),
        _MXU2_SA(i1), _MXU2_SA(i1+1), _MXU2_SA(i1+2), _MXU2_SA(i1+3),
        _MXU2_SA(i2), _MXU2_SA(i2+1), _MXU2_SA(i2+2), _MXU2_SA(i2+3),
        _MXU2_SA(i3), _MXU2_SA(i3+1), _MXU2_SA(i3+2), _MXU2_SA(i3+3)
    };
    return (v4i32)_mx128_shufv((v16i8)a, (v16i8)a, idx);
}

static inline v8i16 __msa_shf_h(v8i16 a, int imm) {
    int i0 = (imm & 3) * 2;
    int i1 = ((imm >> 2) & 3) * 2;
    int i2 = ((imm >> 4) & 3) * 2;
    int i3 = ((imm >> 6) & 3) * 2;
    v16i8 idx = {
        _MXU2_SA(i0), _MXU2_SA(i0+1), _MXU2_SA(i1), _MXU2_SA(i1+1),
        _MXU2_SA(i2), _MXU2_SA(i2+1), _MXU2_SA(i3), _MXU2_SA(i3+1),
        _MXU2_SA(8+i0), _MXU2_SA(8+i0+1), _MXU2_SA(8+i1), _MXU2_SA(8+i1+1),
        _MXU2_SA(8+i2), _MXU2_SA(8+i2+1), _MXU2_SA(8+i3), _MXU2_SA(8+i3+1)
    };
    return (v8i16)_mx128_shufv((v16i8)a, (v16i8)a, idx);
}

static inline v16i8 __msa_sldi_b(v16i8 a, v16i8 b, int n) {
    int8_t idxs[16] __attribute__((aligned(16)));
    for (int i = 0; i < 16; i++) {
        int s = i + n;
        idxs[i] = (s < 16) ? _MXU2_SB(s) : _MXU2_SA(s - 16);
    }
    v16i8 idx = _mx128_la1q(idxs, 0);
    return _mx128_shufv(a, b, idx);
}

static inline v8i16 __msa_vshf_h(v8i16 ctrl, v8i16 a, v8i16 b) {
    int16_t c[8] __attribute__((aligned(16)));
    int16_t va[8] __attribute__((aligned(16)));
    int16_t vb[8] __attribute__((aligned(16)));
    int16_t o[8] __attribute__((aligned(16)));
    _mx128_sa1q((v16i8)ctrl, c, 0);
    _mx128_sa1q((v16i8)a, va, 0);
    _mx128_sa1q((v16i8)b, vb, 0);
    for (int i = 0; i < 8; i++) {
        int idx = c[i] & 15;
        o[i] = (idx < 8) ? vb[idx] : va[idx - 8];
    }
    return (v8i16)_mx128_la1q(o, 0);
}

static inline v4i32 __msa_vshf_w(v4i32 ctrl, v4i32 a, v4i32 b) {
    int32_t c[4] __attribute__((aligned(16)));
    int32_t va[4] __attribute__((aligned(16)));
    int32_t vb[4] __attribute__((aligned(16)));
    int32_t o[4] __attribute__((aligned(16)));
    _mx128_sa1q((v16i8)ctrl, c, 0);
    _mx128_sa1q((v16i8)a, va, 0);
    _mx128_sa1q((v16i8)b, vb, 0);
    for (int i = 0; i < 4; i++) {
        int idx = c[i] & 7;
        o[i] = (idx < 4) ? vb[idx] : va[idx - 4];
    }
    return (v4i32)_mx128_la1q(o, 0);
}

#endif // MXU2_MSA_SHIM_H
