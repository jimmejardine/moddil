#include <stdint.h>

/* A rectangle's area, times the scale the build was configured with. */
int64_t geometry_area(int64_t w, int64_t h) {
    return w * h * GEOMETRY_SCALE;
}
