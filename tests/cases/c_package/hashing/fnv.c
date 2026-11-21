// The C side of package `hashing`, compiled and linked with any program
// that imports it.

#include <stddef.h>
#include <stdint.h>

uint64_t hashing_fnv1a(const uint8_t *data, size_t size) {
    uint64_t h = 14695981039346656037ull;
    for (size_t i = 0; i < size; i++) {
        h ^= data[i];
        h *= 1099511628211ull;
    }
    return h;
}
