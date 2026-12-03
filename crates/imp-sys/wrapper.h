/* The libimp surface we bind. T31 / SDK 1.1.6 headers (en). */

/* C `bool` must NOT become Rust `bool` at this boundary. libimp writes these
 * bytes itself (e.g. IMPEncoderStream.isVI, IMPEncoderPack.frameEnd), and a
 * Rust `bool` holding anything but 0/1 is undefined behaviour: rustc stores
 * enum discriminants in the spare values, so a valid frame was read back as
 * `Result::Err` (garbage error, ~1.98 GB allocation) or `Option::None` (frame
 * never released, encoder starved: 0 fps). `unsigned char` has the same size,
 * alignment and o32 calling convention as `_Bool`, so layouts are unchanged
 * (bindgen's layout tests check this). The headers include <stdbool.h>
 * themselves; it is include-guarded, so including it first makes this stick. */
#include <stdbool.h>
#undef bool
#define bool unsigned char

#include <imp/imp_common.h>
#include <imp/imp_system.h>
#include <imp/imp_isp.h>
#include <imp/imp_framesource.h>
#include <imp/imp_encoder.h>
#include <imp/imp_ivs.h>
#include <imp/imp_ivs_move.h>
#include <imp/imp_ivs_base_move.h>
#include <imp/imp_audio.h>
#include <imp/imp_osd.h>
