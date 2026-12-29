/* C functions the Moddil library `cabi` calls, compiled with it (its manifest's `[c]`): structs
 * by value in each shape the C conventions treat differently, and functions that call back
 * through a function pointer Moddil gives, and variadic functions. */
#include <stdarg.h>
#include <stdint.h>

/* 16 bytes of floats: SSE registers (SysV), float registers (AArch64), a pointer (Windows). */
typedef struct {
    double x, y;
} Point;

/* 8 bytes of integers: one register everywhere. */
typedef struct {
    int32_t a, b;
} Pair;

/* A float and an integer: one of each register (SysV), two words (AArch64). */
typedef struct {
    double d;
    int32_t i;
} Mixed;

/* 24 bytes: in memory (SysV), through a pointer (Windows, AArch64). */
typedef struct {
    int64_t a, b, c;
} Triple;

/* Two floats in 8 bytes: one SSE register (SysV), two float registers (AArch64), one integer
 * register (Windows). */
typedef struct {
    float lo, hi;
} Halves;

Point shape_midpoint(Point a, Point b) {
    Point m = {(a.x + b.x) / 2.0, (a.y + b.y) / 2.0};
    return m;
}

Pair shape_swap(Pair p) {
    Pair s = {p.b, p.a};
    return s;
}

Mixed shape_bump(Mixed m) {
    Mixed r = {m.d + 0.5, m.i + 1};
    return r;
}

Triple shape_rotate(Triple t) {
    Triple r = {t.b, t.c, t.a};
    return r;
}

Halves shape_halves(Halves h) {
    Halves r = {h.hi, h.lo};
    return r;
}

/* Folds `xs` with `f`, from `init`. */
int64_t shape_fold(const int64_t *xs, int64_t n, int64_t (*f)(int64_t, int64_t), int64_t init) {
    int64_t acc = init;
    for (int64_t k = 0; k < n; k++) {
        acc = f(acc, xs[k]);
    }
    return acc;
}

/* Calls `f` on each of 1..=n with the caller's `data`, as C APIs with callbacks do. */
void shape_each(int32_t n, void (*f)(int32_t, void *), void *data) {
    for (int32_t k = 1; k <= n; k++) {
        f(k, data);
    }
}

static int64_t shape_mul(int64_t a, int64_t b) {
    return a * b;
}

static int64_t shape_sub(int64_t a, int64_t b) {
    return a - b;
}

/* A function pointer C gives back: multiplication, or subtraction for 0. */
int64_t (*shape_op(int32_t which))(int64_t, int64_t) {
    return which ? shape_mul : shape_sub;
}

/* The sum of the `n` `int`s after it: more than the registers hold, so some are on the stack. */
int64_t shape_sum(int32_t n, ...) {
    va_list args;
    int64_t sum = 0;
    va_start(args, n);
    for (int32_t k = 0; k < n; k++) {
        sum += va_arg(args, int);
    }
    va_end(args);
    return sum;
}

/* `scale` times the sum of the `n` `double`s after it: a `double` among the parameters, and
 * more after them than the vector registers hold. */
double shape_total(double scale, int32_t n, ...) {
    va_list args;
    double sum = 0.0;
    va_start(args, n);
    for (int32_t k = 0; k < n; k++) {
        sum += va_arg(args, double);
    }
    va_end(args);
    return scale * sum;
}

/* The sum of the arguments after `kinds`, one for each of its characters: `i` an `int`, `l` an
 * `int64_t`, `d` a `double`, `p` a pointer to an `int64_t`, which is also doubled in place. */
double shape_mix(const char *kinds, ...) {
    va_list args;
    double sum = 0.0;
    va_start(args, kinds);
    for (const char *k = kinds; *k; k++) {
        if (*k == 'i') {
            sum += va_arg(args, int);
        } else if (*k == 'l') {
            sum += (double)va_arg(args, int64_t);
        } else if (*k == 'd') {
            sum += va_arg(args, double);
        } else if (*k == 'p') {
            int64_t *p = va_arg(args, int64_t *);
            sum += (double)*p;
            *p *= 2;
        }
    }
    va_end(args);
    return sum;
}

/* Each calls `f` with structs by value, in each shape, and gives what it gives. */
Point shape_with_points(Point (*f)(Point, Point), Point a, Point b) {
    return f(a, b);
}

Pair shape_with_pair(Pair (*f)(Pair), Pair p) {
    return f(p);
}

Mixed shape_with_mixed(Mixed (*f)(Mixed), Mixed m) {
    return f(m);
}

Triple shape_with_triple(Triple (*f)(Triple), Triple t) {
    return f(t);
}

Halves shape_with_halves(Halves (*f)(Halves), Halves h) {
    return f(h);
}

/* Function pointers C gives back, which take and give structs by value. */
Point (*shape_midpoint_fn(void))(Point, Point) {
    return shape_midpoint;
}

Triple (*shape_rotate_fn(void))(Triple) {
    return shape_rotate;
}

static int64_t shape_cells_of[6];

/* Six cells of C's own, holding 1 to 6 again. */
int64_t *shape_cells(void) {
    for (int64_t k = 0; k < 6; k++) {
        shape_cells_of[k] = k + 1;
    }
    return shape_cells_of;
}

/* The sum of the `n` values at `p`, each doubled where it is. */
int64_t shape_double(int64_t *p, int64_t n) {
    int64_t sum = 0;
    for (int64_t k = 0; k < n; k++) {
        sum += p[k];
        p[k] *= 2;
    }
    return sum;
}

static int64_t (*shape_hook)(int64_t, int64_t);

/* Keeps `f`, which `shape_kept` calls: a hook, as an allocator given to a C library is. */
void shape_keep(int64_t (*f)(int64_t, int64_t)) {
    shape_hook = f;
}

int64_t shape_kept(int64_t a, int64_t b) {
    return shape_hook(a, b);
}

static int64_t *shape_held;

/* Keeps `p`, which `shape_held_add` reads and writes through later. */
void shape_hold(int64_t *p) {
    shape_held = p;
}

static const int64_t *shape_seen;

/* Keeps `p`, which `shape_seen_at` reads through later. */
void shape_see(const int64_t *p) {
    shape_seen = p;
}

/* The value `k` after the one `shape_see` was given. */
int64_t shape_seen_at(int64_t k) {
    return shape_seen[k];
}

/* Adds `n` to the value `k` after the one `shape_hold` was given: what it is then. */
int64_t shape_held_add(int64_t k, int64_t n) {
    shape_held[k] += n;
    return shape_held[k];
}
