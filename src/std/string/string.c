// The C side of the `string` package. The generated code includes it after
// `runtime.h` when a program reaches one of these.

// Where the first byte that is not part of valid UTF-8 is, at or after
// `from`, or `size` when there is none.
size_t pithy_string_utf8_end(const uint8_t *data, size_t size, size_t from) {
    return from + pithy_utf8_prefix(data + from, size - from);
}
