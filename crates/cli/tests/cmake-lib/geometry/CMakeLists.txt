cmake_minimum_required(VERSION 3.10)
project(geometry C)

# An option, as a library's own would be: what moddil's manifest passes as `-DGEOMETRY_SCALE=3`.
set(GEOMETRY_SCALE 1 CACHE STRING "what area() multiplies by")

add_library(geometry STATIC area.c)
target_compile_definitions(geometry PRIVATE GEOMETRY_SCALE=${GEOMETRY_SCALE})

# A target the manifest does not ask for, which is not built: its source does not compile.
add_library(unused STATIC unused.c)
