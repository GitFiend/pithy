// The C side of the `string` package. The generated code includes it after
// `runtime.h` when a program reaches one of these, after the tables of
// case.c.

// Where the first byte that is not part of valid UTF-8 is, at or after
// `from`, or `size` when there is none.
size_t pithy_string_utf8_end(const uint8_t *data, size_t size, size_t from) {
    return from + pithy_utf8_prefix(data + from, size - from);
}

// ---- case ----

// The code point that starts at `s[*i]`, moving `*i` past it. The text is
// valid UTF-8, as every `String` is.
static uint32_t pithy_case_next(const uint8_t *s, size_t *i) {
    uint32_t c = s[(*i)++];
    if (c < 0x80) return c;
    int more = c >= 0xF0 ? 3 : c >= 0xE0 ? 2 : 1;
    c &= 0x3F >> more;
    while (more--) c = (c << 6) | (s[(*i)++] & 0x3F);
    return c;
}

// The code point that ends at `s[*i]`, moving `*i` back to its start.
static uint32_t pithy_case_prev(const uint8_t *s, size_t *i) {
    do (*i)--; while ((s[*i] & 0xC0) == 0x80);
    size_t j = *i;
    return pithy_case_next(s, &j);
}

static size_t pithy_case_put(uint8_t *out, uint32_t c) {
    if (c < 0x80) {
        out[0] = (uint8_t)c;
        return 1;
    }
    if (c < 0x800) {
        out[0] = (uint8_t)(0xC0 | c >> 6);
        out[1] = (uint8_t)(0x80 | (c & 0x3F));
        return 2;
    }
    if (c < 0x10000) {
        out[0] = (uint8_t)(0xE0 | c >> 12);
        out[1] = (uint8_t)(0x80 | (c >> 6 & 0x3F));
        out[2] = (uint8_t)(0x80 | (c & 0x3F));
        return 3;
    }
    out[0] = (uint8_t)(0xF0 | c >> 18);
    out[1] = (uint8_t)(0x80 | (c >> 12 & 0x3F));
    out[2] = (uint8_t)(0x80 | (c >> 6 & 0x3F));
    out[3] = (uint8_t)(0x80 | (c & 0x3F));
    return 4;
}

static bool pithy_case_in(const uint32_t (*t)[2], size_t n, uint32_t c) {
    size_t lo = 0, hi = n;
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        if (c < t[mid][0]) hi = mid;
        else if (c > t[mid][1]) lo = mid + 1;
        else return true;
    }
    return false;
}

// Writes what `c` maps to, from a table of runs and one of longer
// mappings, and returns the number of bytes.
static size_t pithy_case_map(uint8_t *out, uint32_t c, const struct pithy_case_run *runs, size_t nruns,
                             const struct pithy_case_special *special, size_t nspecial) {
    size_t lo = 0, hi = nspecial;
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        if (c < special[mid].from) hi = mid;
        else if (c > special[mid].from) lo = mid + 1;
        else {
            size_t n = 0;
            for (int k = 0; k < 3 && special[mid].to[k]; k++) n += pithy_case_put(out + n, special[mid].to[k]);
            return n;
        }
    }
    lo = 0, hi = nruns;
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        if (c < runs[mid].lo) hi = mid;
        else if (c > runs[mid].hi) lo = mid + 1;
        else {
            if ((c - runs[mid].lo) % runs[mid].stride == 0) c = (uint32_t)((int32_t)c + runs[mid].delta);
            break;
        }
    }
    return pithy_case_put(out, c);
}

#define PITHY_CASE_LEN(t) (sizeof(t) / sizeof((t)[0]))

// Whether the "Σ" from `start` to `end` ends a word, and so lowers to "ς":
// skipping case-ignorable code points, a cased one comes before it and none
// comes after it.
static bool pithy_case_final_sigma(const uint8_t *s, size_t size, size_t start, size_t end) {
    bool before = false, after = false;
    size_t i = start;
    while (i > 0) {
        uint32_t c = pithy_case_prev(s, &i);
        if (pithy_case_in(pithy_case_ignorable, PITHY_CASE_LEN(pithy_case_ignorable), c)) continue;
        before = pithy_case_in(pithy_cased, PITHY_CASE_LEN(pithy_cased), c);
        break;
    }
    i = end;
    while (before && i < size) {
        uint32_t c = pithy_case_next(s, &i);
        if (pithy_case_in(pithy_case_ignorable, PITHY_CASE_LEN(pithy_case_ignorable), c)) continue;
        after = pithy_case_in(pithy_cased, PITHY_CASE_LEN(pithy_cased), c);
        break;
    }
    return before && !after;
}

// The text in upper or lower case, in a buffer from `malloc` that the
// caller frees, with its size at `*out_size`. No code point grows to more
// than three times its bytes.
uint8_t *pithy_string_case(const uint8_t *s, size_t size, bool upper, size_t *out_size) {
    size_t cap;
    if (__builtin_mul_overflow(size, (size_t)3, &cap)) pithy_out_of_memory();
    uint8_t *out = malloc(cap + 1);
    if (!out) pithy_out_of_memory();
    size_t n = 0, i = 0;
    while (i < size) {
        if (s[i] < 0x80) {
            uint8_t b = s[i++];
            if (upper && b >= 'a' && b <= 'z') b -= 32;
            if (!upper && b >= 'A' && b <= 'Z') b += 32;
            out[n++] = b;
            continue;
        }
        size_t start = i;
        uint32_t c = pithy_case_next(s, &i);
        if (upper) {
            n += pithy_case_map(out + n, c, pithy_upper_runs, PITHY_CASE_LEN(pithy_upper_runs), pithy_upper_special,
                                PITHY_CASE_LEN(pithy_upper_special));
        } else if (c == 0x3A3 && pithy_case_final_sigma(s, size, start, i)) {
            n += pithy_case_put(out + n, 0x3C2);
        } else {
            n += pithy_case_map(out + n, c, pithy_lower_runs, PITHY_CASE_LEN(pithy_lower_runs), pithy_lower_special,
                                PITHY_CASE_LEN(pithy_lower_special));
        }
    }
    *out_size = n;
    return out;
}
