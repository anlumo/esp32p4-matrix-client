// Kernels for the vector unit of the ESP32-P4 (PIE: eight registers of 16 bytes).
// pie.rs calls them and says what they do; tools/pie_check.py runs them on a PC.
//
// Vector loads and stores ignore the low four bits of the address (three for halves).
// Only a0-a5, t3-t6 (and s0, s1, s8-s11) can be operands of vector instructions.

.macro FUNCTION name
    .section .text.\name, "ax", @progbits
    .global \name
    .type \name, @function
    .balign 4
\name:
.endm

// Rounding down, no special treatment of addresses that are not aligned.
FUNCTION vp8_pie_start
    li a0, 0
    esp.movx.w.cfg a0
    ret

// ---------------------------------------------------------------- Prediction

// 16 bytes from anywhere: \to = bytes at \from. Changes \next.
.macro LOAD to, next, from, step
    esp.ld.128.usar.ip \to, \from, 16
    esp.vld.128.xp \next, \from, \step
    esp.src.q \to, \to, \next
.endm

// Four bytes, the lowest of \from, to where \to points.
.macro STORE4 from, to, stride
    esp.movi.32.a \from, t3, 0
    sw t3, 0(\to)
    add \to, \to, \stride
.endm

// (to, to_stride, from, from_stride, rows)
FUNCTION vp8_pie_copy16
    addi a3, a3, -16
1:  LOAD q0, q1, a2, a3
    addi a4, a4, -1
    esp.vst.128.xp q0, a0, a1
    bnez a4, 1b
    ret

FUNCTION vp8_pie_copy8
    addi a3, a3, -16
1:  LOAD q0, q1, a2, a3
    addi a4, a4, -1
    esp.vst.l.64.xp q0, a0, a1
    bnez a4, 1b
    ret

FUNCTION vp8_pie_copy4
    addi a3, a3, -16
1:  LOAD q0, q1, a2, a3
    addi a4, a4, -1
    STORE4 q0, a0, a1
    bnez a4, 1b
    ret

// Rows of 16 signed pixels for the vertical filter: (to, from, from_stride, rows, filter)
FUNCTION vp8_pie_load
    addi a4, a4, 32
    esp.vld.128.ip q7, a4, 0
    addi a2, a2, -16
1:  LOAD q0, q1, a1, a2
    addi a3, a3, -1
    esp.xorq q0, q0, q7
    esp.vst.128.ip q0, a0, 16
    bnez a3, 1b
    ret

// The same, filtered horizontally. `from` is two pixels to the left of the first one.
// The filter: six factors, then 16 times 64 (rounding), then 16 times 0x80.
.macro FILTER_START
    esp.vld.128.ip q6, a4, 16
    esp.vld.128.ip q5, a4, 16
    esp.vld.128.ip q7, a4, 0
    li a5, 7
.endm

FUNCTION vp8_pie_horizontal16
    FILTER_START
    addi a2, a2, -32
1:  esp.ld.128.usar.ip q0, a1, 16
    esp.vld.128.ip q1, a1, 16
    esp.vld.128.xp q2, a1, a2
    esp.src.q q0, q0, q1
    esp.src.q q1, q1, q2
    esp.xorq q0, q0, q7
    esp.xorq q1, q1, q7
    esp.mov.s8.qacc q5
    esp.vsmulas.s8.qacc q0, q6, 0
    esp.srci.2q q1, q0, 0
    esp.vsmulas.s8.qacc q0, q6, 1
    esp.srci.2q q1, q0, 0
    esp.vsmulas.s8.qacc q0, q6, 2
    esp.srci.2q q1, q0, 0
    esp.vsmulas.s8.qacc q0, q6, 3
    esp.srci.2q q1, q0, 0
    esp.vsmulas.s8.qacc q0, q6, 4
    esp.srci.2q q1, q0, 0
    esp.vsmulas.s8.qacc q0, q6, 5
    addi a3, a3, -1
    esp.srcmb.s8.qacc q2, a5, 1
    esp.vst.128.ip q2, a0, 16
    bnez a3, 1b
    ret

// Only the first eight pixels of each row are right.
FUNCTION vp8_pie_horizontal8
    FILTER_START
    addi a2, a2, -16
1:  LOAD q0, q1, a1, a2
    esp.mov.s8.qacc q5
    esp.xorq q0, q0, q7
    esp.vsmulas.s8.qacc q0, q6, 0
    esp.srci.2q q1, q0, 0
    esp.vsmulas.s8.qacc q0, q6, 1
    esp.srci.2q q1, q0, 0
    esp.vsmulas.s8.qacc q0, q6, 2
    esp.srci.2q q1, q0, 0
    esp.vsmulas.s8.qacc q0, q6, 3
    esp.srci.2q q1, q0, 0
    esp.vsmulas.s8.qacc q0, q6, 4
    esp.srci.2q q1, q0, 0
    esp.vsmulas.s8.qacc q0, q6, 5
    addi a3, a3, -1
    esp.srcmb.s8.qacc q2, a5, 1
    esp.vst.128.ip q2, a0, 16
    bnez a3, 1b
    ret

// Vertical filter over rows of 16 signed pixels: (to, from, to_stride, rows, filter).
// `from` is two rows above the first one.
.macro VERTICAL
    esp.vld.128.ip q0, a1, 16
    esp.mov.s8.qacc q5
    esp.vsmulas.s8.qacc.ld.incp q1, a1, q0, q6, 0
    esp.vsmulas.s8.qacc.ld.incp q2, a1, q1, q6, 1
    esp.vsmulas.s8.qacc.ld.incp q3, a1, q2, q6, 2
    esp.vsmulas.s8.qacc.ld.incp q4, a1, q3, q6, 3
    esp.vsmulas.s8.qacc.ld.incp q0, a1, q4, q6, 4
    addi a3, a3, -1
    esp.vsmulas.s8.qacc q0, q6, 5
    addi a1, a1, -80
    esp.srcmb.s8.qacc q2, a5, 1
    esp.xorq q2, q2, q7
.endm

FUNCTION vp8_pie_vertical16
    FILTER_START
1:  VERTICAL
    esp.vst.128.xp q2, a0, a2
    bnez a3, 1b
    ret

FUNCTION vp8_pie_vertical8
    FILTER_START
1:  VERTICAL
    esp.vst.l.64.xp q2, a0, a2
    bnez a3, 1b
    ret

FUNCTION vp8_pie_vertical4
    FILTER_START
1:  VERTICAL
    STORE4 q2, a0, a2
    bnez a3, 1b
    ret

// Rows of signed pixels as they are: (to, from, to_stride, rows, filter)
.macro STORE_START
    addi a4, a4, 32
    esp.vld.128.ip q7, a4, 0
.endm

FUNCTION vp8_pie_store16
    STORE_START
1:  esp.vld.128.ip q0, a1, 16
    addi a3, a3, -1
    esp.xorq q0, q0, q7
    esp.vst.128.xp q0, a0, a2
    bnez a3, 1b
    ret

FUNCTION vp8_pie_store8
    STORE_START
1:  esp.vld.128.ip q0, a1, 16
    addi a3, a3, -1
    esp.xorq q0, q0, q7
    esp.vst.l.64.xp q0, a0, a2
    bnez a3, 1b
    ret

FUNCTION vp8_pie_store4
    STORE_START
1:  esp.vld.128.ip q0, a1, 16
    addi a3, a3, -1
    esp.xorq q0, q0, q7
    STORE4 q0, a0, a2
    bnez a3, 1b
    ret

// --------------------------------------------------------------- Loop filter

// \d = |a - b|. \d may be \a or \b.
.macro DIFFERENCE d, a, b, temporary
    esp.vsub.u8 \temporary, \b, \a
    esp.vsub.u8 \d, \a, \b
    esp.orq \d, \d, \temporary
.endm

// Reads the 16 segments across an edge: a0 points to the pixels q0, a1 is the distance
// to the next pixel of a segment, a2 the limits (`Limits` in pie.rs). Returns when
// nothing has to be filtered. Otherwise
//   q2-q5 = p1, q1, p0, q0 (signed), q6 = high variance, q7 = to be filtered,
//   t3 = address of p0, a2 = address of the constant 3
.macro EDGE_START
    slli t0, a1, 2
    sub t3, a0, t0
    add t4, a0, a1
    li t5, 1
    esp.movx.w.sar t5
    esp.vld.128.xp q0, t3, a1           // p3
    esp.vld.128.xp q1, t3, a1           // p2
    esp.vld.128.xp q2, t3, a1           // p1
    esp.vld.128.xp q3, t4, a1           // q1
    DIFFERENCE q7, q0, q1, q6
    DIFFERENCE q6, q1, q2, q0
    esp.vld.128.xp q1, t4, a1           // q2
    esp.vld.128.xp q0, t4, a1           // q3
    esp.vmax.u8 q7, q7, q6
    DIFFERENCE q6, q0, q1, q4
    esp.vmax.u8 q7, q7, q6
    DIFFERENCE q6, q1, q3, q4
    esp.vld.128.ip q4, t3, 0            // p0
    esp.vld.128.ip q5, a0, 0            // q0
    esp.vmax.u8 q7, q7, q6
    DIFFERENCE q0, q4, q5, q6
    DIFFERENCE q1, q2, q3, q6
    esp.vldbc.8.ip q6, a2, 1            // 1
    esp.vadd.u8 q0, q0, q0
    esp.vmul.u8 q1, q1, q6              // half of it, SAR is 1
    esp.vldbc.8.ip q6, a2, 1            // limit across the edge
    esp.vadd.u8 q0, q0, q1
    esp.vldbc.8.ip q1, a2, 0            // limit inside
    esp.vcmp.gt.u8 q0, q0, q6
    esp.vcmp.gt.u8 q7, q7, q1
    esp.orq q7, q7, q0
    DIFFERENCE q1, q2, q4, q6
    DIFFERENCE q0, q3, q5, q6
    esp.vmax.u8 q0, q0, q1
    esp.vldbc.8.ip q1, a2, 1            // limit inside
    esp.vldbc.8.ip q6, a2, 1            // threshold for high variance
    esp.vcmp.gt.u8 q1, q0, q1
    esp.vcmp.gt.u8 q6, q0, q6
    esp.orq q7, q7, q1
    esp.notq q7, q7
    esp.max.u32.a q7, t5
    beqz t5, 9f
    esp.vldbc.8.ip q1, a2, 1            // 0x80
    li t5, 4
    li t6, 3
    esp.xorq q2, q2, q1
    esp.xorq q3, q3, q1
    esp.xorq q4, q4, q1
    esp.xorq q5, q5, q1
.endm

// q0 = the change: (p1 - q1) + 3 * (q0 - p0), the first part only with \outer
.macro CHANGE outer
    esp.vsub.s8 q0, q2, q3
    esp.vsub.s8 q1, q5, q4
.ifc \outer, high
    esp.andq q0, q0, q6
.endif
    esp.vadd.s8 q0, q0, q1
    esp.vadd.s8 q0, q0, q1
    esp.vadd.s8 q0, q0, q1
    esp.andq q0, q0, q7
.endm

// Back to pixels, and p1, p0, q0, q1 to the memory.
.macro EDGE_STORE
    esp.xorq q2, q2, q1
    esp.xorq q3, q3, q1
    esp.xorq q4, q4, q1
    esp.xorq q5, q5, q1
    add t4, a0, a1
    esp.vst.128.ip q4, t3, 0
    esp.vst.128.ip q5, a0, 0
    sub t3, t3, a1
    esp.vst.128.ip q3, t4, 0
    esp.vst.128.ip q2, t3, 0
.endm

// Edge between subblocks: (q0, step, limits)
FUNCTION vp8_pie_subblock_edge
    EDGE_START
    CHANGE high
    esp.vldbc.8.ip q7, a2, 0            // 3
    esp.vsadds.s8 q1, q0, t5
    esp.vsadds.s8 q0, q0, t6
    li t5, 1
    esp.vsrd.8 q1, q1, q7
    esp.vsrd.8 q0, q0, q7
    addi a2, a2, -5
    esp.vsub.s8 q5, q5, q1
    esp.vadd.s8 q4, q4, q0
    esp.vldbc.8.ip q7, a2, 4            // 1
    esp.vsadds.s8 q1, q1, t5
    esp.notq q6, q6
    esp.vsrd.8 q1, q1, q7
    esp.andq q0, q1, q6
    esp.vldbc.8.ip q1, a2, 0            // 0x80
    esp.vsub.s8 q3, q3, q0
    esp.vadd.s8 q2, q2, q0
    EDGE_STORE
9:  ret

// Edge between macroblocks: (q0, step, limits)
FUNCTION vp8_pie_macroblock_edge
    EDGE_START
    CHANGE all
    esp.andq q1, q0, q6                 // where the variance is high
    esp.notq q6, q6
    esp.vldbc.8.ip q7, a2, 1            // 3
    esp.andq q0, q0, q6                 // elsewhere
    esp.vsadds.s8 q6, q1, t5
    esp.vsadds.s8 q1, q1, t6
    esp.vsrd.8 q6, q6, q7
    esp.vsrd.8 q1, q1, q7
    esp.vldbc.8.ip q7, a2, 10           // 63, a2 is a multiple of 16 then
    esp.vsub.s8 q5, q5, q6
    esp.vadd.s8 q4, q4, q1
    esp.vld.128.ip q6, a2, -16          // 27, 18, 9
    addi a2, a2, 4
    li a3, 7
    esp.mov.s8.qacc q7
    esp.vsmulas.s8.qacc q0, q6, 0
    esp.srcmb.s8.qacc q1, a3, 1
    esp.mov.s8.qacc q7
    esp.vsub.s8 q5, q5, q1
    esp.vadd.s8 q4, q4, q1
    esp.vsmulas.s8.qacc q0, q6, 1
    esp.srcmb.s8.qacc q1, a3, 1
    esp.mov.s8.qacc q7
    esp.vsub.s8 q3, q3, q1
    esp.vadd.s8 q2, q2, q1
    esp.vldbc.8.ip q1, a2, 0            // 0x80
    esp.vsmulas.s8.qacc q0, q6, 2
    EDGE_STORE
    esp.srcmb.s8.qacc q0, a3, 1
    sub t3, t3, a1
    add t4, t4, a1
    esp.vld.128.ip q2, t3, 0            // p2
    esp.vld.128.ip q3, t4, 0            // q2
    esp.xorq q2, q2, q1
    esp.xorq q3, q3, q1
    esp.vadd.s8 q2, q2, q0
    esp.vsub.s8 q3, q3, q0
    esp.xorq q2, q2, q1
    esp.xorq q3, q3, q1
    esp.vst.128.ip q2, t3, 0
    esp.vst.128.ip q3, t4, 0
9:  ret

// ---------------------------------------------------------- Columns and rows

.macro WORDS_IN q, from, stride
    lw t3, 0(\from)
    add \from, \from, \stride
    lw t4, 0(\from)
    add \from, \from, \stride
    lw t5, 0(\from)
    add \from, \from, \stride
    lw t6, 0(\from)
    add \from, \from, \stride
    esp.movi.32.q \q, t3, 0
    esp.movi.32.q \q, t4, 1
    esp.movi.32.q \q, t5, 2
    esp.movi.32.q \q, t6, 3
.endm

.macro WORDS_OUT q, to, stride
    esp.movi.32.a \q, t3, 0
    esp.movi.32.a \q, t4, 1
    esp.movi.32.a \q, t5, 2
    esp.movi.32.a \q, t6, 3
    sw t3, 0(\to)
    add \to, \to, \stride
    sw t4, 0(\to)
    add \to, \to, \stride
    sw t5, 0(\to)
    add \to, \to, \stride
    sw t6, 0(\to)
    add \to, \to, \stride
.endm

// Four columns of twice eight rows become four rows: (first, second, stride, to)
FUNCTION vp8_pie_columns_in
    WORDS_IN q0, a0, a2
    WORDS_IN q1, a0, a2
    WORDS_IN q2, a1, a2
    WORDS_IN q3, a1, a2
    esp.vunzip.8 q0, q1
    esp.vunzip.8 q2, q3
    esp.vunzip.8 q0, q2
    esp.vunzip.8 q1, q3
    esp.vst.128.ip q0, a3, 16
    esp.vst.128.ip q1, a3, 16
    esp.vst.128.ip q2, a3, 16
    esp.vst.128.ip q3, a3, 16
    ret

// And back: (first, second, stride, from)
FUNCTION vp8_pie_columns_out
    esp.vld.128.ip q0, a3, 16
    esp.vld.128.ip q1, a3, 16
    esp.vld.128.ip q2, a3, 16
    esp.vld.128.ip q3, a3, 16
    esp.vzip.8 q0, q2
    esp.vzip.8 q1, q3
    esp.vzip.8 q0, q1
    esp.vzip.8 q2, q3
    WORDS_OUT q0, a0, a2
    WORDS_OUT q1, a0, a2
    WORDS_OUT q2, a1, a2
    WORDS_OUT q3, a1, a2
    ret

// Eight rows of 16, from a0 in steps of a1, to every second row at a2. Exchanges rows
// and columns together with the other eight rows, except for the last step.
.macro HALF_TRANSPOSE
    esp.vld.128.xp q0, a0, a1
    esp.vld.128.xp q1, a0, a1
    esp.vld.128.xp q2, a0, a1
    esp.vld.128.xp q3, a0, a1
    esp.vld.128.xp q4, a0, a1
    esp.vld.128.xp q5, a0, a1
    esp.vld.128.xp q6, a0, a1
    esp.vld.128.xp q7, a0, a1
    esp.vzip.8 q0, q4
    esp.vzip.8 q1, q5
    esp.vzip.8 q2, q6
    esp.vzip.8 q3, q7
    esp.vzip.8 q0, q2
    esp.vzip.8 q1, q3
    esp.vzip.8 q4, q6
    esp.vzip.8 q5, q7
    esp.vzip.8 q0, q1
    esp.vzip.8 q2, q3
    esp.vzip.8 q4, q5
    esp.vzip.8 q6, q7
    esp.vst.128.xp q0, a2, a3
    esp.vst.128.xp q1, a2, a3
    esp.vst.128.xp q2, a2, a3
    esp.vst.128.xp q3, a2, a3
    esp.vst.128.xp q4, a2, a3
    esp.vst.128.xp q5, a2, a3
    esp.vst.128.xp q6, a2, a3
    esp.vst.128.xp q7, a2, a3
.endm

// 16 x 16 pixels, rows become columns: (from, from_stride, to, to_stride)
FUNCTION vp8_pie_transpose16
    mv t0, a0
    mv t1, a1
    mv t2, a2
    mv a6, a3
    slli a1, a1, 1
    slli a3, a3, 1
    HALF_TRANSPOSE
    add a0, t0, t1
    add a2, t2, a6
    HALF_TRANSPOSE
    mv a0, t2
    mv a3, a6
    li t0, 4
    mv a2, a0
1:  esp.vld.128.xp q0, a0, a3
    esp.vld.128.xp q1, a0, a3
    esp.vld.128.xp q2, a0, a3
    esp.vld.128.xp q3, a0, a3
    addi t0, t0, -1
    esp.vzip.8 q0, q1
    esp.vzip.8 q2, q3
    esp.vst.128.xp q0, a2, a3
    esp.vst.128.xp q1, a2, a3
    esp.vst.128.xp q2, a2, a3
    esp.vst.128.xp q3, a2, a3
    bnez t0, 1b
    ret

// Rows of eight from two places side by side: (first, second, stride, to, rows)
FUNCTION vp8_pie_pairs_in
1:  esp.vld.l.64.xp q0, a0, a2
    esp.vld.h.64.xp q0, a1, a2
    addi a4, a4, -1
    esp.vst.128.ip q0, a3, 16
    bnez a4, 1b
    ret

// And back: (first, second, stride, from, rows)
FUNCTION vp8_pie_pairs_out
1:  esp.vld.128.ip q0, a3, 16
    addi a4, a4, -1
    esp.vst.l.64.xp q0, a0, a2
    esp.vst.h.64.xp q0, a1, a2
    bnez a4, 1b
    ret

// ------------------------------------------------------------------ Residual

// Adds a number to 4 x 4 pixels: (to, stride, number from -255 to 255)
FUNCTION vp8_pie_add_dc
    mv a3, a0
    WORDS_IN q0, a0, a1
    bltz a2, 1f
    esp.vsadds.u8 q0, q0, a2
    WORDS_OUT q0, a3, a1
    ret
1:  neg a2, a2
    esp.vssubs.u8 q0, q0, a2
    WORDS_OUT q0, a3, a1
    ret

// ------------------------------------------------------------------- Picture

// Two rows for the PPA and the H.264 encoder, U Y Y ... and V Y Y ...:
// (y, u or v, to, blocks of 32 pixels)
FUNCTION vp8_pie_pack
1:  esp.vld.128.ip q1, a0, 16
    esp.vld.128.ip q2, a0, 16
    esp.vld.128.ip q0, a1, 16
    esp.vunzip.8 q1, q2
    addi a3, a3, -1
    esp.vzipt.8 q0, q1, q2
    esp.vst.128.ip q0, a2, 16
    esp.vst.128.ip q1, a2, 16
    esp.vst.128.ip q2, a2, 16
    bnez a3, 1b
    ret
