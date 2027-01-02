#include "geometry.h"

/* A shim of the mod's own, a part of its C apart from the library: a cube's volume through the
 * library's area, whose header it finds through `{geometry}`. */
int64_t shim_volume(int64_t side) {
    return geometry_area(side, side) * side;
}
