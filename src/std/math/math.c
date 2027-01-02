// The C side of the `math` package, included as `os.c` is. Each function is
// one of <math.h>, or a macro of it, under a name of the package's own, apart
// from those at the end.

#include <math.h>
#include <string.h>

double pithy_math_inf(void) { return INFINITY; }
double pithy_math_nan(void) { return NAN; }
double pithy_math_sqrt(double x) { return sqrt(x); }
float pithy_math_sqrtf(float x) { return sqrtf(x); }
double pithy_math_cbrt(double x) { return cbrt(x); }
float pithy_math_cbrtf(float x) { return cbrtf(x); }
double pithy_math_exp(double x) { return exp(x); }
float pithy_math_expf(float x) { return expf(x); }
double pithy_math_log(double x) { return log(x); }
float pithy_math_logf(float x) { return logf(x); }
double pithy_math_log2(double x) { return log2(x); }
float pithy_math_log2f(float x) { return log2f(x); }
double pithy_math_log10(double x) { return log10(x); }
float pithy_math_log10f(float x) { return log10f(x); }
double pithy_math_sin(double x) { return sin(x); }
float pithy_math_sinf(float x) { return sinf(x); }
double pithy_math_cos(double x) { return cos(x); }
float pithy_math_cosf(float x) { return cosf(x); }
double pithy_math_tan(double x) { return tan(x); }
float pithy_math_tanf(float x) { return tanf(x); }
double pithy_math_asin(double x) { return asin(x); }
float pithy_math_asinf(float x) { return asinf(x); }
double pithy_math_acos(double x) { return acos(x); }
float pithy_math_acosf(float x) { return acosf(x); }
double pithy_math_atan(double x) { return atan(x); }
float pithy_math_atanf(float x) { return atanf(x); }
double pithy_math_floor(double x) { return floor(x); }
float pithy_math_floorf(float x) { return floorf(x); }
double pithy_math_ceil(double x) { return ceil(x); }
float pithy_math_ceilf(float x) { return ceilf(x); }
double pithy_math_round(double x) { return round(x); }
float pithy_math_roundf(float x) { return roundf(x); }
double pithy_math_trunc(double x) { return trunc(x); }
float pithy_math_truncf(float x) { return truncf(x); }
double pithy_math_abs(double x) { return fabs(x); }
float pithy_math_absf(float x) { return fabsf(x); }
double pithy_math_pow(double x, double y) { return pow(x, y); }
float pithy_math_powf(float x, float y) { return powf(x, y); }
double pithy_math_atan2(double y, double x) { return atan2(y, x); }
float pithy_math_atan2f(float y, float x) { return atan2f(y, x); }
double pithy_math_hypot(double x, double y) { return hypot(x, y); }
float pithy_math_hypotf(float x, float y) { return hypotf(x, y); }
double pithy_math_min(double a, double b) { return fmin(a, b); }
float pithy_math_minf(float a, float b) { return fminf(a, b); }
double pithy_math_max(double a, double b) { return fmax(a, b); }
float pithy_math_maxf(float a, float b) { return fmaxf(a, b); }
bool pithy_math_is_nan(double x) { return isnan(x); }
bool pithy_math_is_nanf(float x) { return isnan(x); }
bool pithy_math_is_finite(double x) { return isfinite(x); }
bool pithy_math_is_finitef(float x) { return isfinite(x); }

// A float's bits, and the float with them.
uint64_t pithy_math_bits(double x) { uint64_t r; memcpy(&r, &x, sizeof r); return r; }
uint32_t pithy_math_bitsf(float x) { uint32_t r; memcpy(&r, &x, sizeof r); return r; }
double pithy_math_from_bits(uint64_t x) { double r; memcpy(&r, &x, sizeof r); return r; }
float pithy_math_from_bitsf(uint32_t x) { float r; memcpy(&r, &x, sizeof r); return r; }

// Whether `a op b` overflows its type, with the result, wrapped when it does,
// in `*r`. One for each of `add`, `sub` and `mul` and each integer type.
#define PITHY_MATH_CHECKED(name, T) \
    bool pithy_math_add_##name(T a, T b, T *r) { return __builtin_add_overflow(a, b, r); } \
    bool pithy_math_sub_##name(T a, T b, T *r) { return __builtin_sub_overflow(a, b, r); } \
    bool pithy_math_mul_##name(T a, T b, T *r) { return __builtin_mul_overflow(a, b, r); }

PITHY_MATH_CHECKED(i8, int8_t)
PITHY_MATH_CHECKED(i16, int16_t)
PITHY_MATH_CHECKED(i32, int32_t)
PITHY_MATH_CHECKED(i64, int64_t)
PITHY_MATH_CHECKED(u8, uint8_t)
PITHY_MATH_CHECKED(u16, uint16_t)
PITHY_MATH_CHECKED(u32, uint32_t)
PITHY_MATH_CHECKED(u64, uint64_t)
PITHY_MATH_CHECKED(usize, size_t)
#undef PITHY_MATH_CHECKED
