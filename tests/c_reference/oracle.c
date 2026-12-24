/* Test oracle adapted from gtkpod-libgpod's itdb_zlib.c and
 * ithumb-writer.c (LGPL-2.1-or-later). This isolates their compression
 * envelope and RGB packing logic from GLib and GdkPixbuf. */
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include <math.h>
#include <sys/stat.h>
#include <time.h>
#ifdef _WIN32
#include <windows.h>
#include <fcntl.h>
#include <io.h>
#else
#include <dlfcn.h>
#endif

typedef unsigned long z_ulong;
typedef z_ulong (*bound_fn)(z_ulong);
typedef int (*compress_fn)(unsigned char *, z_ulong *, const unsigned char *, z_ulong, int);

/* Big-endian MHOD type 3, using strlen where upstream's BE branch leaves len
 * uninitialized. This characterizes the documented UTF-8 layout safely. */
static int big_endian_photo_filename(void) {
    const unsigned char *name = (const unsigned char *)":Thumbs:F10_1.ithmb";
    size_t len = strlen((const char *)name), total = (36 + len + 3) & ~(size_t)3;
    unsigned char out[128] = {0};
    memcpy(out, "dohm", 4);
    out[7] = 24;
    out[8] = (unsigned char)(total >> 24); out[9] = (unsigned char)(total >> 16);
    out[10] = (unsigned char)(total >> 8); out[11] = (unsigned char)total;
    out[13] = 3; out[15] = (unsigned char)(total - 36 - len);
    out[24] = (unsigned char)(len >> 24); out[25] = (unsigned char)(len >> 16);
    out[26] = (unsigned char)(len >> 8); out[27] = (unsigned char)len;
    out[28] = 1;
    memcpy(out + 36, name, len);
    return fwrite(out, 1, total, stdout) == total ? 0 : 6;
}

/* A complete fixed big-endian PhotoDB fixture, transcribed from the record
 * layouts in db-artwork-writer.c. Type-3 length uses strlen to avoid its
 * uninitialized upstream BE local variable. */
static unsigned char photo_be_out[4096];
static size_t photo_be_pos;
static void photo_be16(size_t at, uint16_t value) {
    photo_be_out[at] = (unsigned char)(value >> 8); photo_be_out[at + 1] = (unsigned char)value;
}
static void photo_be32(size_t at, uint32_t value) {
    photo_be_out[at] = (unsigned char)(value >> 24); photo_be_out[at + 1] = (unsigned char)(value >> 16);
    photo_be_out[at + 2] = (unsigned char)(value >> 8); photo_be_out[at + 3] = (unsigned char)value;
}
static size_t photo_be_header(const char *tag, size_t length) {
    size_t at = photo_be_pos;
    photo_be_out[at] = tag[3]; photo_be_out[at + 1] = tag[2];
    photo_be_out[at + 2] = tag[1]; photo_be_out[at + 3] = tag[0];
    photo_be32(at + 4, (uint32_t)length);
    photo_be_pos += length;
    return at;
}
static void photo_be_string(uint16_t kind, const char *text) {
    size_t len = strlen(text), padding = (4 - (36 + len) % 4) % 4;
    size_t at = photo_be_header("mhod", 36 + len + padding);
    photo_be32(at + 4, 24);
    photo_be32(at + 8, (uint32_t)(36 + len + padding));
    photo_be16(at + 12, kind);
    photo_be_out[at + 15] = (unsigned char)padding;
    photo_be32(at + 24, (uint32_t)len);
    photo_be_out[at + 28] = kind == 1 ? 0 : 1;
    memcpy(photo_be_out + at + 36, text, len);
}
static int big_endian_photo_database(void) {
    size_t root, section, list, photo, wrapper, image, album, member, fmt;
    memset(photo_be_out, 0, sizeof(photo_be_out)); photo_be_pos = 0;
    root = photo_be_header("mhfd", 0x84);
    photo_be32(root + 16, 2); photo_be32(root + 20, 3); photo_be32(root + 28, 102); photo_be_out[root + 48] = 2;
    section = photo_be_header("mhsd", 0x60); photo_be16(section + 12, 1);
    list = photo_be_header("mhli", 0x5c); photo_be32(list + 8, 1);
    photo = photo_be_header("mhii", 0x98); photo_be32(photo + 12, 1); photo_be32(photo + 16, 64);
    photo_be32(photo + 24, 66);
    wrapper = photo_be_header("mhod", 24); photo_be16(wrapper + 12, 2);
    image = photo_be_header("mhni", 0x4c); photo_be32(image + 12, 1); photo_be32(image + 16, 10);
    photo_be32(image + 24, 16); photo_be16(image + 32, 2); photo_be16(image + 34, 4);
    photo_be_string(3, ":Thumbs:F10_1.ithmb");
    photo_be32(image + 8, (uint32_t)(photo_be_pos - image));
    photo_be32(wrapper + 8, (uint32_t)(photo_be_pos - wrapper));
    photo_be32(photo + 8, (uint32_t)(photo_be_pos - photo));
    photo_be32(section + 8, (uint32_t)(photo_be_pos - section));
    section = photo_be_header("mhsd", 0x60); photo_be16(section + 12, 2);
    list = photo_be_header("mhla", 0x5c); photo_be32(list + 8, 1);
    album = photo_be_header("mhba", 0x94); photo_be32(album + 12, 1); photo_be32(album + 16, 1);
    photo_be32(album + 20, 101); photo_be_out[album + 30] = 1; photo_be32(album + 60, 100);
    photo_be_string(1, "Photo Library");
    member = photo_be_header("mhia", 40); photo_be32(member + 8, 40); photo_be32(member + 16, 64);
    photo_be32(album + 8, (uint32_t)(photo_be_pos - album));
    photo_be32(section + 8, (uint32_t)(photo_be_pos - section));
    section = photo_be_header("mhsd", 0x60); photo_be16(section + 12, 3);
    list = photo_be_header("mhlf", 0x5c); photo_be32(list + 8, 1);
    fmt = photo_be_header("mhif", 0x7c); photo_be32(fmt + 8, 0x7c); photo_be32(fmt + 16, 10); photo_be32(fmt + 20, 16);
    photo_be32(section + 8, (uint32_t)(photo_be_pos - section));
    photo_be32(root + 8, (uint32_t)photo_be_pos);
    return fwrite(photo_be_out, 1, photo_be_pos, stdout) == photo_be_pos ? 0 : 6;
}

static int compressed_db(void) {
    size_t len = 0, cap = 4096, n;
    unsigned char *data = malloc(cap), *output;
    uint32_t header, total;
    z_ulong compressed_len;
    bound_fn bound;
    compress_fn compress2_ptr;
    if (!data) return 2;
    while ((n = fread(data + len, 1, cap - len, stdin)) != 0) {
        len += n;
        if (len == cap) { cap *= 2; data = realloc(data, cap); if (!data) return 2; }
    }
    if (len < 0xa9) return 3;
    header = (uint32_t)data[4] | ((uint32_t)data[5]<<8) | ((uint32_t)data[6]<<16) | ((uint32_t)data[7]<<24);
    total = (uint32_t)data[8] | ((uint32_t)data[9]<<8) | ((uint32_t)data[10]<<16) | ((uint32_t)data[11]<<24);
    if (header < 0xa9 || total < header || total > len) return 3;
#ifdef _WIN32
    HMODULE lib = LoadLibraryA("zlib1.dll");
    if (!lib) return 4;
    bound = (bound_fn)GetProcAddress(lib, "compressBound");
    compress2_ptr = (compress_fn)GetProcAddress(lib, "compress2");
#else
    void *lib = dlopen("libz.so.1", RTLD_NOW);
    if (!lib) lib = dlopen("libz.dylib", RTLD_NOW);
    if (!lib) return 4;
    bound = (bound_fn)dlsym(lib, "compressBound");
    compress2_ptr = (compress_fn)dlsym(lib, "compress2");
#endif
    if (!bound || !compress2_ptr) return 4;
    compressed_len = bound(total - header);
    output = malloc(header + compressed_len);
    if (!output) return 2;
    data[0xa8] = 1;
    memcpy(output, data, header);
    if (compress2_ptr(output + header, &compressed_len, data + header, total - header, 1) != 0) return 5;
    total = (uint32_t)(header + compressed_len);
    output[8] = (unsigned char)total; output[9] = (unsigned char)(total >> 8);
    output[10] = (unsigned char)(total >> 16); output[11] = (unsigned char)(total >> 24);
    if (fwrite(output, 1, total, stdout) != total) return 6;
    free(output); free(data);
    return 0;
}

/* libgpod's get_RGB_565_pixel/get_RGB_555_pixel arithmetic, with explicit
 * endian output in place of its get_gint16 helper. */
static uint16_t rgb565(const unsigned char *pixel) {
    int r = pixel[0], g = pixel[1], b = pixel[2];
    r >>= 3; g >>= 2; b >>= 3;
    r = (r << 11) & 0xf800; g = (g << 5) & 0x07e0; b &= 0x001f;
    return (uint16_t)(r | g | b);
}
static uint16_t rgb555(const unsigned char *pixel, int has_alpha) {
    int r = pixel[0], g = pixel[1], b = pixel[2], a = has_alpha ? pixel[3] : 1;
    r >>= 3; g >>= 3; b >>= 3;
    return (uint16_t)(((a << 15) & 0x8000) | ((r << 10) & 0x7c00) | ((g << 5) & 0x03e0) | (b & 0x1f));
}

/* Fixed 4x4 RGB565 photo image, using libgpod's pixel packer. */
static int photo_rgb565(void) {
    unsigned char pixels[4 * 4 * 3];
    int i;
    if (fread(pixels, 1, sizeof(pixels), stdin) != sizeof(pixels)) return 3;
    for (i = 0; i < 16; i++) {
        uint16_t pixel = rgb565(pixels + i * 3);
        unsigned char bytes[2] = {(unsigned char)pixel, (unsigned char)(pixel >> 8)};
        if (fwrite(bytes, 1, 2, stdout) != 2) return 6;
    }
    return 0;
}

/* Model libgpod moving the last referenced slot into a deleted hole. */
static int photo_merge_refs(void) {
    unsigned char slots[] = {'A', 'B', 'C', 'D'};
    int refs[] = {0, 2, 3, 3}, i;
    slots[1] = slots[3];
    for (i = 0; i < 4; i++) if (refs[i] == 3) refs[i] = 1;
    for (i = 0; i < 4; i++) if (fwrite(&slots[refs[i]], 1, 1, stdout) != 1) return 6;
    return 0;
}

/* Fixed fixture using libgpod's hole-filling and shared-offset update order. */
static int photo_merge_file(void) {
    unsigned char slots[] = "AAAABBBBCCCCDDDD";
    unsigned offsets[] = {0, 8, 12, 12};
    unsigned target, i, last;
    for (target = 0; target < 12; target += 4) {
        int occupied = 0;
        last = 0;
        for (i = 0; i < 4; i++) {
            if (offsets[i] == target) occupied = 1;
            if (offsets[i] > last) last = offsets[i];
        }
        if (!occupied) {
            memcpy(slots + target, slots + last, 4);
            for (i = 0; i < 4; i++) if (offsets[i] == last) offsets[i] = target;
        }
    }
    return fwrite(slots, 1, 12, stdout) == 12 ? 0 : 6;
}

static int photo_merge_multiple(void) {
    unsigned char slots[] = "AAAABBBBCCCCDDDDEEEEFFFFGGGGHHHH";
    unsigned offsets[] = {4, 12, 24, 28, 28};
    unsigned target, i, last;
    for (target = 0; target < 16; target += 4) {
        int occupied = 0;
        last = 0;
        for (i = 0; i < 5; i++) {
            if (offsets[i] == target) occupied = 1;
            if (offsets[i] > last) last = offsets[i];
        }
        if (!occupied) {
            memcpy(slots + target, slots + last, 4);
            for (i = 0; i < 5; i++) if (offsets[i] == last) offsets[i] = target;
        }
    }
    if (fwrite(slots, 1, 16, stdout) != 16) return 6;
    for (i = 0; i < 5; i++) if (putchar(slots[offsets[i]]) == EOF) return 6;
    return 0;
}

/* Quadrant order copied from libgpod's derange_pixels. */
static void derange(uint16_t *out, const uint16_t *in, int width, int height, int stride) {
    int half = width / 2;
    if (width == 1) { *out = *in; return; }
    derange(out, in, half, height / 2, stride);
    derange(out + half * (height / 2), in + (height / 2) * stride, half, height / 2, stride);
    derange(out + 2 * half * (height / 2), in + half, half, height / 2, stride);
    derange(out + 3 * half * (height / 2), in + (height / 2) * stride + half, half, height / 2, stride);
}
static int recursive_pixels(const char *mode) {
    uint16_t src[24] = {0}, out[16] = {0};
    int i, j, side = strstr(mode, "odd") ? 3 : 4;
    int stride = strstr(mode, "aligned") ? side + 2 : side;
    int little = strstr(mode, "le") != NULL;
    for (i = 0; i < side; i++) for (j = 0; j < side; j++) {
        int n = i * side + j;
        unsigned char rgb[3] = {(unsigned char)(n*13), (unsigned char)(n*7), (unsigned char)(n*3)};
        src[i * stride + j] = rgb555(rgb, 0);
    }
    derange(out, src, side, side, stride);
    for (i = 0; i < side * side; i++) {
        unsigned char bytes[2] = {(unsigned char)(little ? out[i] : out[i] >> 8), (unsigned char)(little ? out[i] >> 8 : out[i])};
        if (fwrite(bytes, 1, 2, stdout) != 2) return 6;
    }
    return 0;
}

/* libgpod's get_RGB_888_pixel returns guint16, then pack_RGB_888 stores the
 * truncated result in a native-endian guint32 destination. */
static int rgb888_pixels(const char *mode) {
    const unsigned char pixels[32] = {
        255,0,0,0, 0,255,0,128, 0,0,255,255, 88,99,77,66,
        14,25,36,19, 127,128,129,20, 250,245,240,30, 66,77,88,99
    };
    const unsigned char background[4] = {31,63,127,254};
    uint16_t marker = 1;
    int host_little = *(unsigned char *)&marker, little = strstr(mode, "le") != NULL;
    int x, y;
    for (y = 0; y < 4; y++) for (x = 0; x < 5; x++) {
        int in_image = y >= 1 && y < 3 && x >= 1 && x < 4;
        const unsigned char *p = in_image ? pixels + (y-1)*16 + (x-1)*4 : background;
        uint32_t alpha = in_image ? 255u : p[3];
        uint32_t val = (alpha<<24) | ((uint32_t)p[0]<<16) | ((uint32_t)p[1]<<8) | p[2];
        uint32_t stored;
        if (host_little != little) val = ((val & 0x000000ffu)<<24) | ((val & 0x0000ff00u)<<8) | ((val & 0x00ff0000u)>>8) | ((val & 0xff000000u)>>24);
        stored = (uint16_t)val;
        if (fwrite(&stored, 1, 4, stdout) != 4) return 6;
    }
    return 0;
}

/* Full-canvas subset of libgpod's pack_I420 and pack_UYVY. The unused I420
 * tail is initialized for this oracle; the original allocation is uninitialized. */
static int yuv_pixels(const char *mode) {
    unsigned char out[32] = {0};
    int x, y, planar = strncmp(mode, "i420", 4) == 0;
    int padded = strstr(mode, "padded") != NULL;
    int width = strstr(mode, "oddwidth") ? 3 : 4;
    int height = strstr(mode, "oddheight") ? 3 : 4;
    int area = width * height;
    for (y = 0; y < height; y++) for (x = 0; x < width; x++) {
        int i = y * width + x, n = padded ? y * 3 + x : i;
        int r = (padded && (x >= 3 || y >= 3)) ? 0 : n * 13;
        int g = (padded && (x >= 3 || y >= 3)) ? 0 : n * 7;
        int b = (padded && (x >= 3 || y >= 3)) ? 0 : n * 3;
        int yy = ((66*r + 129*g + 25*b + 128) >> 8) + 16;
        int u = ((-38*r - 74*g + 112*b + 128) >> 8) + 128;
        int v = ((112*r - 94*g - 18*b + 128) >> 8) + 128;
        if (planar) {
            int chroma = (y/2)*(width/2) + x/2;
            out[i] = (unsigned char)yy; out[area+chroma] = (unsigned char)u; out[area+area/4+chroma] = (unsigned char)v;
        } else {
            int row = (y % 2 == 0) ? (y/2)*width*2 : area+(y/2)*width*2;
            int pos = row + (x/2)*4;
            if (x % 2 == 0) { out[pos] = (unsigned char)u; out[pos+1] = (unsigned char)yy; out[pos+2] = (unsigned char)v; }
            else out[pos+3] = (unsigned char)yy;
        }
    }
    return fwrite(out, 1, 2 * area, stdout) == (size_t)(2 * area) ? 0 : 6;
}
static int packed_pixels(const char *mode) {
    const unsigned char pixels[32] = {
        255,0,0,0, 0,255,0,128, 0,0,255,255, 88,99,77,66,
        14,25,36,19, 127,128,129,20, 250,245,240,30, 66,77,88,99
    };
    const unsigned char background[4] = {31,63,127,254};
    int is555 = strstr(mode, "555") != NULL, little = strstr(mode, "le") != NULL;
    int x, y, repeat, slots = strstr(mode, "slots") != NULL;
    /* Target 5x4, row alignment 16 bytes, top/left padding 1 pixel. */
    for (repeat = 0; repeat < (slots ? 2 : 1); repeat++) {
    for (y = 0; y < 4; y++) for (x = 0; x < 8; x++) {
        int in_image = y >= 1 && y < 3 && x >= 1 && x < 4;
        const unsigned char *p = in_image ? pixels + (y-1)*16 + (x-1)*4 : background;
        uint16_t packed = is555 ? rgb555(p, !in_image) : rgb565(p);
        unsigned char bytes[2] = {(unsigned char)(little ? packed : packed >> 8), (unsigned char)(little ? packed >> 8 : packed)};
        if (fwrite(bytes, 1, 2, stdout) != 2) return 6;
    }
    if (slots) { unsigned char pad[8] = {0}; if (fwrite(pad, 1, 8, stdout) != 8) return 6; }
    }
    return 0;
}

static int glib_collation(void) {
    char input[8192];
    size_t len = fread(input, 1, sizeof(input), stdin);
    char *second;
    int (*collate)(const char *, const char *);
    const char *path = getenv("RPODLIB_GLIB_PATH");
    if (!path || len < 2 || input[len - 1] != '\0') return 7;
    second = memchr(input, '\0', len);
    if (!second || second + 1 >= input + len) return 7;
#ifdef _WIN32
    HMODULE lib = LoadLibraryExA(path, NULL, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
    if (!lib) return 8;
    collate = (int (*)(const char *, const char *))GetProcAddress(lib, "g_utf8_collate");
#else
    void *lib = dlopen(path, RTLD_NOW);
    if (!lib) return 8;
    collate = (int (*)(const char *, const char *))dlsym(lib, "g_utf8_collate");
#endif
    if (!collate) return 8;
    printf("%d\n", collate(input, second + 1));
    return 0;
}

static int gdk_rotation(const char *mode) {
    unsigned char pixels[36] = {
        1,0,0,11, 2,0,0,12, 9,9,9,9,
        3,0,0,13, 4,0,0,14, 9,9,9,9,
        5,0,0,15, 6,0,0,16, 9,9,9,9
    };
    const char *path = getenv("RPODLIB_GDK_PIXBUF_PATH");
    void *(*make)(const unsigned char *, int, int, int, int, int, int, void *, void *);
    void *(*rotate)(const void *, int);
    void *(*scale_simple)(const void *, int, int, int);
    unsigned char *(*get_pixels)(const void *);
    int (*get_width)(const void *), (*get_height)(const void *), (*get_stride)(const void *);
    void *src, *out;
    int width, height, stride, y, angle = atoi(mode + 6);
    int native = strncmp(mode, "rotate-native", 13) == 0;
    int sized = strncmp(mode, "rotate-pixbuf-size", 18) == 0;
    int artwork = strncmp(mode, "rotate-artwork-metadata", 23) == 0;
    int channels = strcmp(mode, "rotate-native-rgb") == 0 ||
        strcmp(mode, "rotate-pixbuf-size-rgb") == 0 ||
        strcmp(mode, "rotate-artwork-metadata-rgb") == 0 ? 3 : 4;
    if (!path) return 7;
#ifdef _WIN32
    HMODULE lib = LoadLibraryExA(path, NULL, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
    if (!lib) return 8;
    #define SYM(name) GetProcAddress(lib, name)
#else
    void *lib = dlopen(path, RTLD_NOW);
    if (!lib) return 8;
    #define SYM(name) dlsym(lib, name)
#endif
    make = (void *(*)(const unsigned char *, int, int, int, int, int, int, void *, void *))SYM("gdk_pixbuf_new_from_data");
    rotate = (void *(*)(const void *, int))SYM("gdk_pixbuf_rotate_simple");
    get_pixels = (unsigned char *(*)(const void *))SYM("gdk_pixbuf_get_pixels");
    get_width = (int (*)(const void *))SYM("gdk_pixbuf_get_width");
    get_height = (int (*)(const void *))SYM("gdk_pixbuf_get_height");
    get_stride = (int (*)(const void *))SYM("gdk_pixbuf_get_rowstride");
    if (!make || !rotate || !get_pixels || !get_width || !get_height || !get_stride) return 8;
    src = make(pixels, 0, channels == 4, 8, 2, 3, 12, NULL, NULL);
    if (!src) return 8;
    /* itdb_artwork_set_thumbnail_from_pixbuf records rowstride * height
       and the current Unix time before it attaches the pixbuf. */
    if (artwork) {
        printf("%d %lld\n", get_stride(src) * get_height(src), (long long)time(NULL));
        return 0;
    }
    /* For the pixbuf-backed list branch libgpod returns the original pixbuf. */
    if (sized) {
        int w, h;
        if (scanf("%d %d", &w, &h) != 2) return 2;
        scale_simple = (void *(*)(const void *, int, int, int))SYM("gdk_pixbuf_scale_simple");
        if (!scale_simple) return 8;
        /* itdb_thumb_to_pixbuf_at_size, ITDB_THUMB_TYPE_PIXBUF. */
        out = w != -1 && h != -1 && w != 0 && h != 0
            ? scale_simple(src, w, h, 2) : src;
    } else {
        out = native ? src : rotate(src, angle);
    }
    if (!out) return sized ? 0 : 8;
    width = get_width(out); height = get_height(out); stride = get_stride(out);
    if (sized && (putchar(width) == EOF || putchar(height) == EOF || putchar(channels) == EOF)) return 6;
    for (y = 0; y < height; y++) {
        if (fwrite(get_pixels(out) + y*stride, 1, width*channels, stdout) != (size_t)(width*channels)) return 6;
    }
    return 0;
}

static int gdk_decode_scale(const char *mode) {
    unsigned char input[65536], header[3];
    size_t len = fread(input, 1, sizeof(input), stdin);
    const char *path = getenv("RPODLIB_GDK_PIXBUF_PATH");
    void *(*loader_new)(void), *(*get_pixbuf)(void *), *(*rotate)(void *, int);
    int (*loader_write)(void *, const unsigned char *, size_t, void **), (*loader_close)(void *, void **);
    int (*get_width)(void *), (*get_height)(void *), (*get_channels)(void *), (*get_stride)(void *);
    unsigned char *(*get_pixels)(void *);
    void *(*scale_simple)(void *, int, int, int), *(*pixbuf_new)(int, int, int, int, int);
    void (*fill)(void *, uint32_t), (*scale)(void *, void *, int, int, int, int, double, double, double, double, int);
    void *loader, *source, *turned, *result;
    int iw, ih, channels, width, height, stride, y, crop = strcmp(mode, "crop") == 0;
    int file = strcmp(mode, "native_file") == 0 || strcmp(mode, "sized_file") == 0;
    int memory = strcmp(mode, "native_memory") == 0 || strcmp(mode, "sized_memory") == 0;
    int request_width, request_height, resize = 0;
    const unsigned char *payload = input;
    double ws, hs, factor;
    if (!path || !len) return 7;
    if (strncmp(mode, "sized_", 6) == 0) {
        unsigned char *newline = memchr(input, '\n', len);
        if (!newline) return 2;
        *newline = '\0';
        if (sscanf((const char *)input, "%d %d", &request_width, &request_height) != 2) return 2;
        payload = newline + 1;
        resize = request_width != -1 && request_height != -1 &&
            request_width != 0 && request_height != 0;
    }
#ifdef _WIN32
    HMODULE lib = LoadLibraryExA(path, NULL, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
    if (!lib) return 8;
    #define GS(name) GetProcAddress(lib, name)
#else
    void *lib = dlopen(path, RTLD_NOW);
    if (!lib) return 8;
    #define GS(name) dlsym(lib, name)
#endif
    loader_new = (void *(*)(void))GS("gdk_pixbuf_loader_new");
    loader_write = (int (*)(void *, const unsigned char *, size_t, void **))GS("gdk_pixbuf_loader_write");
    loader_close = (int (*)(void *, void **))GS("gdk_pixbuf_loader_close");
    get_pixbuf = (void *(*)(void *))GS("gdk_pixbuf_loader_get_pixbuf");
    rotate = (void *(*)(void *, int))GS("gdk_pixbuf_rotate_simple");
    get_width = (int (*)(void *))GS("gdk_pixbuf_get_width");
    get_height = (int (*)(void *))GS("gdk_pixbuf_get_height");
    get_channels = (int (*)(void *))GS("gdk_pixbuf_get_n_channels");
    get_stride = (int (*)(void *))GS("gdk_pixbuf_get_rowstride");
    get_pixels = (unsigned char *(*)(void *))GS("gdk_pixbuf_get_pixels");
    scale_simple = (void *(*)(void *, int, int, int))GS("gdk_pixbuf_scale_simple");
    pixbuf_new = (void *(*)(int, int, int, int, int))GS("gdk_pixbuf_new");
    fill = (void (*)(void *, uint32_t))GS("gdk_pixbuf_fill");
    scale = (void (*)(void *, void *, int, int, int, int, double, double, double, double, int))GS("gdk_pixbuf_scale");
    if (!loader_new || !loader_write || !loader_close || !get_pixbuf || !rotate || !get_width || !get_height || !get_channels || !get_stride || !get_pixels || !scale_simple || !pixbuf_new || !fill || !scale) return 8;
    if (file) {
        struct { uint32_t domain; int code; char *message; } *error = NULL;
        if (len == sizeof(input)) return 8;
        input[len] = '\0';
        if (resize) {
            void *(*load_at_size)(const char *, int, int, void **);
#ifdef _WIN32
            load_at_size = (void *(*)(const char *, int, int, void **))GS("gdk_pixbuf_new_from_file_at_size_utf8");
            if (!load_at_size)
#endif
                load_at_size = (void *(*)(const char *, int, int, void **))GS("gdk_pixbuf_new_from_file_at_size");
            if (!load_at_size) return 8;
            result = load_at_size((const char *)payload, request_width, request_height, (void **)&error);
            if (!result && error) fprintf(stderr, "%s\n", error->message);
            goto output;
        }
        void *(*load_file)(const char *, void **);
#ifdef _WIN32
        load_file = (void *(*)(const char *, void **))GS("gdk_pixbuf_new_from_file_utf8");
        if (!load_file)
#endif
            load_file = (void *(*)(const char *, void **))GS("gdk_pixbuf_new_from_file");
        if (!load_file) return 8;
        result = load_file((const char *)payload, (void **)&error);
        if (!result && error) fprintf(stderr, "%s\n", error->message);
        goto output;
    }
    loader = loader_new();
    if (memory) {
        if (!loader) return 8;
        if (resize) {
            void (*set_size)(void *, int, int) =
                (void (*)(void *, int, int))GS("gdk_pixbuf_loader_set_size");
            if (!set_size) return 8;
            set_size(loader, request_width, request_height);
        }
        loader_write(loader, payload, len - (size_t)(payload - input), NULL);
        loader_close(loader, NULL);
        result = get_pixbuf(loader);
        goto output;
    }
    if (!loader || !loader_write(loader, input, len, NULL) || !loader_close(loader, NULL)) return 8;
    source = get_pixbuf(loader);
    turned = rotate(source, 90);
    if (!turned) return 8;
    iw = get_width(turned); ih = get_height(turned); channels = get_channels(turned);
    ws = 7.0 / iw; hs = 5.0 / ih;
    if (!crop) {
        if (ws < hs) { width = 7; height = (int)fmin(ceil(ih * ws), 5); }
        else if (ws > hs) { width = (int)fmin(ceil(iw * hs), 7); height = 5; }
        else { width = 7; height = 5; }
        result = scale_simple(turned, width, height, 2);
    } else {
        width = 7; height = 5; factor = fmax(ws, hs);
        result = pixbuf_new(0, channels == 4, 8, width, height);
        if (!result) return 8;
        fill(result, 0xffffffff);
        scale(turned, result, 0, 0, width, height, round((width - iw*factor)/2), round((height - ih*factor)/2), factor, factor, 2);
    }
output:
    if (!result) return file || memory ? 0 : 8;
    width = get_width(result); height = get_height(result); channels = get_channels(result);
    stride = get_stride(result);
    header[0] = (unsigned char)width; header[1] = (unsigned char)height; header[2] = (unsigned char)channels;
    if (fwrite(header, 1, 3, stdout) != 3) return 6;
    for (y = 0; y < height; y++) if (fwrite(get_pixels(result) + y*stride, 1, width*channels, stdout) != (size_t)(width*channels)) return 6;
    return 0;
}

/* Dimensions and offsets from ithumb_writer_scale_and_crop. */
static void scale_plan(int iw, int ih, int width, int height, int crop) {
    double ws = (double)width / iw, hs = (double)height / ih;
    if (!crop) {
        int sw, sh;
        if (ws < hs) { sw = width; sh = (int)fmin(ceil(ih * ws), height); }
        else if (ws > hs) { sw = (int)fmin(ceil(iw * hs), width); sh = height; }
        else { sw = width; sh = height; }
        printf("%d,%d,0,0\n", sw, sh);
    } else {
        double scale = fmax(ws, hs);
        int ox = (int)round((width - iw * scale) / 2);
        int oy = (int)round((height - ih * scale) / 2);
        printf("%d,%d,%d,%d\n", width, height, ox, oy);
    }
}

/* itdb_thumb.c, itdb_thumb_to_pixbuf_at_size, IPOD branch.
 * Input dimensions are in file order. The C reader prepends each item. */
static int ipod_preview(void) {
    struct item { int width, height; } items[16];
    int count, width, height;
    if (scanf("%d", &count) != 1 || count < 1 || count > 16) return 2;
    for (int i = 0; i < count; ++i) {
        if (scanf("%d%d", &items[i].width, &items[i].height) != 2 ||
            items[i].width <= 0 || items[i].height <= 0) return 2;
    }
    while (scanf("%d%d", &width, &height) == 2) {
        int w = width, h = height;
        if (width == -1 || height == -1) w = h = INT32_MAX;
        struct item *chosen = NULL;
        for (int i = count - 1; i >= 0; --i) {
            struct item *item = &items[i];
            if (!chosen) chosen = item;
            if (chosen->width > w && chosen->height > h) {
                if (item->width >= w && item->height >= h) {
                    if (item->width < chosen->width || item->height < chosen->height)
                        chosen = item;
                }
            }
            if (chosen->width < w || chosen->height < h) {
                if (item->width > chosen->width || item->height > chosen->height)
                    chosen = item;
            }
        }
        double scale = 1;
        if (width > 0 && height > 0) {
            double sx = (double)width / chosen->width, sy = (double)height / chosen->height;
            scale = sx < sy ? sx : sy;
        }
        printf("%d,%d,%d\n", (int)(chosen - items),
               (int)(chosen->width * scale), (int)(chosen->height * scale));
    }
    return 0;
}

/* itdb_artwork.c unpack_I420 and unpack_UYVY, for a 4x4 canvas. */
static unsigned char limit8bit(float x) {
    return x >= 255 ? 255 : x <= 0 ? 0 : (unsigned char)x;
}

static int decode_yuv(int planar) {
    unsigned char data[32];
    if (fread(data, 1, sizeof(data), stdin) != sizeof(data)) return 2;
    int fields[] = {0, 16};
    for (int row = 0; row < 4; ++row) {
        for (int col = 0; col < 4; col += 2) {
            int u, v, y[2];
            if (planar) {
                int chroma = (row / 2) * 2 + col / 2;
                u = data[16 + chroma];
                v = data[20 + chroma];
                y[0] = data[4 * row + col];
                y[1] = data[4 * row + col + 1];
            } else {
                int *pos = &fields[row % 2];
                u = data[(*pos)++];
                y[0] = data[(*pos)++];
                v = data[(*pos)++];
                y[1] = data[(*pos)++];
            }
            for (int i = 0; i < 2; ++i) {
                putchar(limit8bit((y[planar ? i : 0]-16)*1.164 + (v-128)*1.596));
                putchar(limit8bit((y[i]-16)*1.164 - (v-128)*0.813 - (u-128)*0.391));
                putchar(limit8bit((y[i]-16)*1.164 + (u-128)*2.018));
            }
        }
    }
    return 0;
}

int main(int argc, char **argv) {
#ifdef _WIN32
    _setmode(_fileno(stdin), _O_BINARY);
    _setmode(_fileno(stdout), _O_BINARY);
#endif
    if (argc != 2) return 1;
    /* Metadata assignments in itdb_artwork_set_thumbnail and _from_data. */
    if (strcmp(argv[1], "artwork_file_metadata") == 0) {
        char path[4096];
        size_t len = fread(path, 1, sizeof(path) - 1, stdin);
#ifdef _WIN32
        struct _stat64 source;
        wchar_t wide_path[4096];
#else
        struct stat source;
#endif
        path[len] = '\0';
#ifdef _WIN32
        if (!MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, -1, wide_path, 4096)) return 2;
        if (_wstat64(wide_path, &source) != 0) return 2;
#else
        if (stat(path, &source) != 0) return 2;
#endif
        printf("%u %lld\n", (unsigned int)(uint32_t)source.st_size, (long long)source.st_mtime);
        return 0;
    }
    if (strcmp(argv[1], "artwork_data_metadata") == 0) {
        uint32_t len = 0;
        while (getchar() != EOF) ++len;
        printf("%u %lld\n", (unsigned int)len, (long long)time(NULL));
        return 0;
    }
    if (strcmp(argv[1], "ipod_preview") == 0) return ipod_preview();
    if (strcmp(argv[1], "decode_i420") == 0) return decode_yuv(1);
    if (strcmp(argv[1], "decode_uyvy") == 0) return decode_yuv(0);
    if (strcmp(argv[1], "compress") == 0) return compressed_db();
    if (strcmp(argv[1], "photo565") == 0) return photo_rgb565();
    /* write_pixels for Touch format 3004: 6160 packed bytes in an 8192-byte slot. */
    if (strcmp(argv[1], "photo_padded_slot") == 0) {
        unsigned char slot[8192] = {0};
        if (fread(slot, 1, 6160, stdin) != 6160) return 2;
        return fwrite(slot, 1, sizeof(slot), stdout) == sizeof(slot) ? 0 : 6;
    }
    /* Three writes to one existing append-mode file. */
    if (strcmp(argv[1], "photo_append_three") == 0) {
        unsigned char slot[32];
        int i;
        if (fread(slot, 1, sizeof(slot), stdin) != sizeof(slot)) return 2;
        for (i = 0; i < 3; i++) if (fwrite(slot, 1, sizeof(slot), stdout) != sizeof(slot)) return 6;
        return 0;
    }
    /* Delete the first of five slots, fill the hole from the last, then append. */
    if (strcmp(argv[1], "photo_compact_append") == 0) {
        unsigned char slots[6][32];
        int i;
        if (fread(slots, 32, 6, stdin) != 6) return 2;
        memcpy(slots[0], slots[4], 32);
        for (i = 0; i < 4; i++) if (fwrite(slots[i], 32, 1, stdout) != 1) return 6;
        return fwrite(slots[5], 32, 1, stdout) == 1 ? 0 : 6;
    }
    /* Compact five slots after removing the first, then append two photos. */
    if (strcmp(argv[1], "photo_compact_append_two") == 0) {
        unsigned char slots[7][32];
        int i;
        if (fread(slots, 32, 7, stdin) != 7) return 2;
        memcpy(slots[0], slots[4], 32);
        for (i = 0; i < 4; i++) if (fwrite(slots[i], 32, 1, stdout) != 1) return 6;
        return fwrite(slots[5], 32, 2, stdout) == 2 ? 0 : 6;
    }
    /* Model ithumb_writer_update with two existing files and a small limit.
       Input: two compacted slots, two slots in file 2, six pending slots. */
    if (strcmp(argv[1], "photo_rollover_files") == 0) {
        unsigned char slots[10][4], output[4][12];
        size_t used[4] = {8, 8, 0, 0}, file = 0, i;
        if (fread(slots, 4, 10, stdin) != 10) return 2;
        memcpy(output[0], slots, 8);
        memcpy(output[1], &slots[2], 8);
        for (i = 4; i < 10; i++) {
            while (used[file] >= 10) file++;
            memcpy(output[file] + used[file], slots[i], 4);
            used[file] += 4;
        }
        for (i = 0; i < 4; i++) if (fwrite(output[i], 1, used[i], stdout) != used[i]) return 6;
        return 0;
    }
    /* Three existing files have two 4-byte slots each. */
    if (strcmp(argv[1], "photo_rollover_three_files") == 0) {
        unsigned char slots[12][4], output[4][12];
        size_t used[4] = {8, 8, 8, 0}, file = 0, i;
        if (fread(slots, 4, 12, stdin) != 12) return 2;
        memcpy(output[0], slots, 8);
        memcpy(output[1], &slots[2], 8);
        memcpy(output[2], &slots[4], 8);
        for (i = 6; i < 12; i++) {
            while (used[file] >= 10) file++;
            memcpy(output[file] + used[file], slots[i], 4);
            used[file] += 4;
        }
        for (i = 0; i < 4; i++) if (fwrite(output[i], 1, used[i], stdout) != used[i]) return 6;
        return 0;
    }
    /* Rollover with 8192-byte physical slots and a three-slot file limit.
       This models slot movement, not libgpod's size-based padded compactor. */
    if (strcmp(argv[1], "photo_padded_rollover_three_files") == 0) {
        const size_t slot = 8192;
        unsigned char *input = (unsigned char *)malloc(12 * slot);
        unsigned char *output = (unsigned char *)malloc(12 * slot);
        size_t used[4] = {2, 2, 2, 0}, file = 0, i;
        if (!input || !output) { free(input); free(output); return 2; }
        if (fread(input, slot, 12, stdin) != 12) { free(input); free(output); return 2; }
        for (i = 0; i < 3; i++) memcpy(output + i * 3 * slot, input + i * 2 * slot, 2 * slot);
        for (i = 6; i < 12; i++) {
            while (used[file] >= 3) file++;
            memcpy(output + (file * 3 + used[file]++) * slot, input + i * slot, slot);
        }
        i = fwrite(output, slot, 12, stdout);
        free(input); free(output);
        return i == 12 ? 0 : 6;
    }
    /* Map the shared-photo fixture back to its retained and pending slots. */
    if (strcmp(argv[1], "photo_padded_rollover_shared_refs") == 0) {
        const size_t slot = 8192;
        const int indexes[] = {0, 1, 1, 2, 3, 4, 5, 5, 6, 7, 8, 9, 10, 11};
        unsigned char *input = (unsigned char *)malloc(12 * slot);
        size_t i;
        if (!input) return 2;
        if (fread(input, slot, 12, stdin) != 12) { free(input); return 2; }
        for (i = 0; i < sizeof(indexes) / sizeof(indexes[0]); i++)
            if (putchar(input[indexes[i] * slot]) == EOF) { free(input); return 6; }
        free(input);
        return 0;
    }
    /* The deleted album removes one photo, while a second photo sharing its
       padded slot remains referenced in the library and another album. */
    if (strcmp(argv[1], "photo_padded_rollover_after_album_delete") == 0) {
        const size_t slot = 8192;
        const int indexes[] = {0, 1, 2, 3, 4, 5, 5, 6, 7, 8, 9, 10, 11};
        unsigned char *input = (unsigned char *)malloc(12 * slot);
        size_t i;
        if (!input) return 2;
        if (fread(input, slot, 12, stdin) != 12) { free(input); return 2; }
        for (i = 0; i < sizeof(indexes) / sizeof(indexes[0]); i++)
            if (putchar(input[indexes[i] * slot]) == EOF) { free(input); return 6; }
        free(input);
        return 0;
    }
    /* Preserve the entire physical slot shared with the deleted photo. */
    if (strcmp(argv[1], "photo_padded_survivor_after_album_delete") == 0) {
        const size_t slot = 8192;
        unsigned char *input = (unsigned char *)malloc(12 * slot);
        size_t written;
        if (!input) return 2;
        if (fread(input, slot, 12, stdin) != 12) { free(input); return 2; }
        written = fwrite(input + slot, 1, slot, stdout);
        free(input);
        return written == slot ? 0 : 6;
    }
    /* Touch 1 photo formats from itdb_device.c; list construction reverses
       the source table before write_mhif emits width * height * 2. */
    if (strcmp(argv[1], "photo_changed_sysinfo_formats") == 0) {
        const int formats[][3] = {{3004, 56, 55}, {3011, 80, 79}, {3009, 160, 120}, {3008, 640, 480}};
        int i;
        for (i = 3; i >= 0; i--) printf("%d:%d\n", formats[i][0], formats[i][1] * formats[i][2] * 2);
        return 0;
    }
    /* write_mhlf/write_mhif for the two device formats in the fixture. */
    if (strcmp(argv[1], "photo_format_list") == 0) {
        /* SysInfoExtended parsing prepends each entry to the list. */
        const int formats[][3] = {{11, 3, 2}, {10, 2, 1}};
        size_t i;
        for (i = 0; i < sizeof(formats) / sizeof(formats[0]); i++)
            printf("%d:%d\n", formats[i][0], formats[i][1] * formats[i][2] * 2);
        return 0;
    }
    /* mhlf followed by two mhif records, using libgpod's packed layouts. */
    if (strcmp(argv[1], "photo_format_records") == 0) {
        unsigned char output[0x5c + 2 * 0x7c] = {0};
        const unsigned int ids[] = {11, 10}, sizes[] = {12, 4};
        int big, i;
        if (scanf("%d", &big) != 1) return 2;
        memcpy(output, big ? "flhm" : "mhlf", 4);
        output[big ? 7 : 4] = 0x5c;
        output[big ? 11 : 8] = 2;
        for (i = 0; i < 2; i++) {
            unsigned char *record = output + 0x5c + i * 0x7c;
            memcpy(record, big ? "fihm" : "mhif", 4);
            record[big ? 7 : 4] = 0x7c;
            record[big ? 11 : 8] = 0x7c;
            record[big ? 19 : 16] = (unsigned char)ids[i];
            record[big ? 23 : 20] = (unsigned char)sizes[i];
        }
        return fwrite(output, 1, sizeof(output), stdout) == sizeof(output) ? 0 : 6;
    }
    /* SysInfoExtended prepends the three entries; write_mhlf emits all. */
    if (strcmp(argv[1], "photo_duplicate_format_records") == 0) {
        unsigned char output[0x5c + 3 * 0x7c] = {0};
        const unsigned int sizes[] = {12, 4, 4};
        int big, i;
        if (scanf("%d", &big) != 1) return 2;
        memcpy(output, big ? "flhm" : "mhlf", 4);
        output[big ? 7 : 4] = 0x5c;
        output[big ? 11 : 8] = 3;
        for (i = 0; i < 3; i++) {
            unsigned char *record = output + 0x5c + i * 0x7c;
            memcpy(record, big ? "fihm" : "mhif", 4);
            record[big ? 7 : 4] = record[big ? 11 : 8] = 0x7c;
            record[big ? 19 : 16] = 10;
            record[big ? 23 : 20] = (unsigned char)sizes[i];
        }
        return fwrite(output, 1, sizeof(output), stdout) == sizeof(output) ? 0 : 6;
    }
    /* write_mhlf/write_mhif retains a format with a zero dimension. */
    if (strcmp(argv[1], "photo_zero_format_record") == 0) {
        unsigned char output[0x5c + 0x7c] = {0};
        unsigned char *record = output + 0x5c;
        int big;
        if (scanf("%d", &big) != 1) return 2;
        memcpy(output, big ? "flhm" : "mhlf", 4);
        output[big ? 7 : 4] = 0x5c;
        output[big ? 11 : 8] = 1;
        memcpy(record, big ? "fihm" : "mhif", 4);
        record[big ? 7 : 4] = record[big ? 11 : 8] = 0x7c;
        record[big ? 19 : 16] = 7;
        return fwrite(output, 1, sizeof(output), stdout) == sizeof(output) ? 0 : 6;
    }
    /* itdb_photodb_parse creates the master album only when both lists are empty. */
    /* ASCII case matching used for device path components. */
    /* Defensive recovery-note ending model; this is a port extension, not
       behavior from the upstream libgpod writer. Input is arbitrary bytes. */
    if (strcmp(argv[1], "photo_recovery_note_ending") == 0) {
        static const char end[] = "[End of recovery note]\n";
        static const char truncated[] = "\n[Recovery note truncated; inspect retained files for omitted details.]\n";
        unsigned char bytes[2048];
        size_t len = fread(bytes, 1, sizeof(bytes), stdin), end_len = sizeof(end) - 1;
        size_t truncated_len = sizeof(truncated) - 1;
        int result = 1;
        if (len >= end_len && memcmp(bytes + len - end_len, end, end_len) == 0) {
            result = 2;
            if (len >= end_len + truncated_len &&
                memcmp(bytes + len - end_len - truncated_len, truncated, truncated_len) == 0) result = 3;
        }
        printf("%d", result);
        return 0;
    }
    /* Defensive model of case-equivalent recovery note selection. */
    /* Defensive model for post-commit cleanup and SysInfo status bits. */
    if (strcmp(argv[1], "photo_post_commit_status") == 0) {
        int cleanup_failed, sysinfo_failed;
        if (scanf("%d %d", &cleanup_failed, &sysinfo_failed) != 2) return 2;
        putchar((char)('1' + (cleanup_failed != 0) + 2 * (sysinfo_failed != 0)));
        return 0;
    }
    if (strcmp(argv[1], "photo_recovery_note_names") == 0) {
        static const char target[] = "recovery.txt";
        int count, i, matches = 0;
        char name[256];
        if (scanf("%d", &count) != 1 || count < 0 || count > 100) return 2;
        for (i = 0; i < count; ++i) {
            size_t j;
            if (scanf("%255s", name) != 1) return 2;
            if (strlen(name) != sizeof(target) - 1) continue;
            for (j = 0; j < sizeof(target) - 1; ++j) {
                unsigned char c = (unsigned char)name[j];
                if (c >= 'A' && c <= 'Z') c += 'a' - 'A';
                if (c != (unsigned char)target[j]) break;
            }
            if (j == sizeof(target) - 1) ++matches;
        }
        putchar(matches > 1 ? '2' : matches == 1 ? '1' : '0');
        return 0;
    }
    if (strcmp(argv[1], "photo_case_name_match") == 0) {
        char left[256], right[256];
        size_t i;
        if (scanf("%255s %255s", left, right) != 2) return 2;
        for (i = 0; left[i] && right[i]; i++) {
            unsigned char a = (unsigned char)left[i], b = (unsigned char)right[i];
            if (a >= 'A' && a <= 'Z') a += 'a' - 'A';
            if (b >= 'A' && b <= 'Z') b += 'a' - 'A';
            if (a != b) { putchar('0'); return 0; }
        }
        putchar(left[i] == right[i] ? '1' : '0');
        return 0;
    }
    if (strcmp(argv[1], "photo_empty_parse_master") == 0) {
        int photos, albums;
        if (scanf("%d %d", &photos, &albums) != 2) return 2;
        printf("%d", albums + (photos == 0 && albums == 0));
        return 0;
    }
    /* itdb_photodb_parse with a missing Photo Database. */
    if (strcmp(argv[1], "photo_missing_database") == 0) {
        int photos_dir_exists;
        if (scanf("%d", &photos_dir_exists) != 1) return 2;
        printf("%d", photos_dir_exists ? 1 : 0);
        return 0;
    }
    /* g_list_remove deletes the first matching member of a non-master album. */
    if (strcmp(argv[1], "photo_album_remove_once") == 0) {
        int members[] = {64, 64, 65, 64}, count = 4, removes, i, j;
        if (scanf("%d", &removes) != 1) return 2;
        while (removes-- > 0) {
            for (i = 0; i < count; i++) if (members[i] == 64) break;
            if (i < count) { for (j = i; j + 1 < count; j++) members[j] = members[j + 1]; count--; }
        }
        for (i = 0; i < count; i++) printf("%d%s", members[i], i + 1 == count ? "" : ",");
        return 0;
    }
    /* Remove an album containing three references to photo 1. Global
       photo removal also removes that photo from the surviving album. */
    if (strcmp(argv[1], "photo_remove_album_shared") == 0) {
        int photos[14], keep[] = {1, 2}, photo_count = 14, keep_count = 2;
        int delete_members[] = {1, 1, 1}, i, j;
        for (i = 0; i < 14; i++) photos[i] = i;
        for (i = 0; i < 3; i++) {
            int selected = delete_members[i];
            for (j = 0; j < photo_count; j++) if (photos[j] == selected) {
                int k; for (k = j; k + 1 < photo_count; k++) photos[k] = photos[k + 1];
                photo_count--; break;
            }
            for (j = 0; j < keep_count;) {
                if (keep[j] == selected) { int k; for (k = j; k + 1 < keep_count; k++) keep[k] = keep[k + 1]; keep_count--; }
                else j++;
            }
        }
        printf("%d,%d", photo_count, keep_count);
        return 0;
    }
    /* A detached album retains duplicate identities while a shared-slot
       photo is deleted. Prune both stale entries and retain both survivors. */
    if (strcmp(argv[1], "photo_padded_detached_recovery") == 0) {
        int members[] = {1, 2, 1, 2}, photo_count = 13, count = 4, i, j;
        for (i = 0; i < count;) {
            if (members[i] == 1) {
                for (j = i; j + 1 < count; j++) members[j] = members[j + 1];
                count--;
            } else i++;
        }
        printf("%d,%d", photo_count, count);
        for (i = 0; i < count; i++) printf(",%d", members[i] + 1);
        return 0;
    }
    /* Detached album stores pointers to photos 1 and 2, including a
       duplicate. Removing photo 0 and renumbering leaves pointers intact. */
    if (strcmp(argv[1], "photo_detached_album") == 0) {
        const int photo_payloads[] = {111, 222, 333};
        const int members[] = {1, 2, 1};
        size_t i;
        for (i = 0; i < 3; i++) printf("%d%s", photo_payloads[members[i]], i == 2 ? "" : ",");
        return 0;
    }
    /* A second detached album remains live while the first is reattached,
       written, and removed without deleting its photos. */
    if (strcmp(argv[1], "photo_two_detached_albums") == 0) {
        const int payloads[] = {111, 222, 333};
        const int members[] = {2, 1, 2};
        size_t i;
        for (i = 0; i < 3; i++) printf("%d%s", payloads[members[i]], i == 2 ? "" : ",");
        return 0;
    }
    /* Remove both occurrences of a deleted photo from a detached album. */
    if (strcmp(argv[1], "photo_detached_album_recovery") == 0) {
        int members[] = {222, 333, 222}, count = 3, i, j;
        for (i = 0; i < count;) {
            if (members[i] == 222) {
                for (j = i; j + 1 < count; j++) members[j] = members[j + 1];
                count--;
            } else i++;
        }
        for (i = 0; i < count; i++) printf("%d%s", members[i], i + 1 == count ? "" : ",");
        return 0;
    }
    /* Defensive model for retaining a generated output changed before
       failed-write cleanup; partial planned prefixes may be removed. */
    if (strcmp(argv[1], "photo_generated_cleanup_safe") == 0) {
        char planned[256], current[256];
        size_t planned_len, current_len;
        if (scanf("%255s %255s", planned, current) != 2) return 2;
        planned_len = strlen(planned); current_len = strlen(current);
        putchar(current_len <= planned_len && memcmp(planned, current, current_len) == 0 ? '1' : '0');
        return 0;
    }
    /* Defensive model of a compacted output assembled from two source
       slots and a tail before failed-write cleanup. */
    if (strcmp(argv[1], "photo_compacted_cleanup_safe") == 0) {
        char source[256], tail[256], current[512], expected[768];
        unsigned int first, second, slot;
        size_t source_len, expected_len, current_len, tail_len;
        if (scanf("%255s %u %u %u %255s %511s", source, &first, &second, &slot, tail, current) != 6) return 2;
        source_len = strlen(source); tail_len = strlen(tail); current_len = strlen(current);
        if ((size_t)first + slot > source_len || (size_t)second + slot > source_len ||
            (size_t)slot * 2 + tail_len > sizeof(expected)) return 2;
        memcpy(expected, source + first, slot);
        memcpy(expected + slot, source + second, slot);
        memcpy(expected + slot * 2, tail, tail_len);
        expected_len = (size_t)slot * 2 + tail_len;
        putchar(current_len <= expected_len && memcmp(expected, current, current_len) == 0 ? '1' : '0');
        return 0;
    }
    /* Padded compaction cleanup model: source slots 0 and 2, then one
       generated slot. The current file may contain only a partial prefix. */
    if (strcmp(argv[1], "photo_padded_compacted_cleanup_safe") == 0) {
        const size_t slot = 8192;
        unsigned char source[8192 * 3], tail[8192], expected[8192 * 3], actual[8192 * 3 + 1], size_bytes[4];
        size_t current_len;
        if (fread(source, slot, 3, stdin) != 3 || fread(tail, slot, 1, stdin) != 1 ||
            fread(size_bytes, 1, 4, stdin) != 4) return 2;
        current_len = (size_t)size_bytes[0] | ((size_t)size_bytes[1] << 8) |
                      ((size_t)size_bytes[2] << 16) | ((size_t)size_bytes[3] << 24);
        if (current_len > sizeof(actual) || fread(actual, 1, current_len, stdin) != current_len) return 2;
        memcpy(expected, source, slot);
        memcpy(expected + slot, source + slot * 2, slot);
        memcpy(expected + slot * 2, tail, slot);
        putchar(current_len <= sizeof(expected) && memcmp(expected, actual, current_len) == 0 ? '1' : '0');
        return 0;
    }
    /* Independent model of the Rust safety check before truncating an
       appended thumbnail. This check is stricter than the C writer. */
    if (strcmp(argv[1], "photo_append_rollback_safe") == 0) {
        char original[256], current[512], suffix[256];
        size_t base_len, current_len, suffix_len, extra;
        if (scanf("%255s %511s %255s", original, current, suffix) != 3) return 2;
        base_len = strlen(original); current_len = strlen(current); suffix_len = strlen(suffix);
        if (current_len < base_len || current_len - base_len > suffix_len ||
            memcmp(original, current, base_len) != 0) { putchar('0'); return 0; }
        extra = current_len - base_len;
        putchar(memcmp(current + base_len, suffix, extra) == 0 ? '1' : '0');
        return 0;
    }
    if (strcmp(argv[1], "photo_append_limit") == 0) {
        unsigned long long existing, pending, slot, limit, appended = 0;
        if (scanf("%llu %llu %llu %llu", &existing, &pending, &slot, &limit) != 4 || !slot) return 2;
        while (pending >= slot && existing < limit) {
            existing += slot; pending -= slot; appended += slot;
        }
        printf("%llu", appended);
        return 0;
    }
    if (strcmp(argv[1], "photo_merge_refs") == 0) return photo_merge_refs();
    if (strcmp(argv[1], "photo_merge_file") == 0) return photo_merge_file();
    if (strcmp(argv[1], "photo_merge_multiple") == 0) return photo_merge_multiple();
    if (strcmp(argv[1], "photo_empty_mhii") == 0) {
        unsigned char record[0x98] = {0};
        int big;
        if (scanf("%d", &big) != 1) return 2;
        memcpy(record, big ? "iihm" : "mhii", 4);
        record[big ? 7 : 4] = 0x98;
        record[big ? 11 : 8] = 0x98;
        record[big ? 19 : 16] = 64;
        record[big ? 27 : 20] = 66;
        return fwrite(record, 1, sizeof(record), stdout) == sizeof(record) ? 0 : 6;
    }
    /* Two device formats; the third file is outside the configured formats. */
    if (strcmp(argv[1], "photo_retired_files") == 0) {
        int live10, live11;
        if (scanf("%d %d", &live10, &live11) != 2) return 2;
        printf("%d%d0", !live10, !live11);
        return 0;
    }
    /* ithmb_rearrange_existing_thumbnails: format 10, indices [0, 50). */
    if (strcmp(argv[1], "photo_orphan_scan") == 0) {
        const char *files[] = {"F10_0.ithmb", "F10_1.ithmb", "F10_49.ithmb",
            "F10_50.ithmb", "F11_1.ithmb", "F10_01.ithmb", "notes.txt"};
        char name[64];
        int i, j, remove;
        for (i = 0; i < 7; i++) {
            remove = 0;
            for (j = 0; j < 50; j++) {
                snprintf(name, sizeof(name), "F10_%d.ithmb", j);
                if (!strcmp(files[i], name) && strcmp(files[i], "F10_1.ithmb")) remove = 1;
            }
            putchar(remove ? '1' : '0');
        }
        return 0;
    }
    if (strcmp(argv[1], "host_timezone") == 0) {
#ifdef _WIN32
        long seconds_west;
        _tzset();
        if (_get_timezone(&seconds_west) != 0) return 2;
        printf("%ld", -seconds_west);
#else
        time_t now = time(NULL);
        struct tm *local = localtime(&now);
        if (!local) return 2;
        printf("%ld", (long)local->tm_gmtoff);
#endif
        return 0;
    }
    /* Defensive device-write validation, stricter than libgpod's cast. */
    if (strcmp(argv[1], "photo_raw_timestamp_in_range") == 0) {
        long long value;
        if (scanf("%lld", &value) != 1) return 2;
        putchar(value >= 0 && (unsigned long long)value <= UINT32_MAX ? '1' : '0');
        return 0;
    }
    /* The two guint32 date fields written to mhii, in device byte order. */
    if (strcmp(argv[1], "photo_mhii_dates") == 0) {
        unsigned int creation, digitized;
        int big_endian, i;
        if (scanf("%d %u %u", &big_endian, &creation, &digitized) != 3) return 2;
        for (i = 0; i < 8; ++i) {
            uint32_t date = i < 4 ? creation : digitized;
            int byte = big_endian ? 3 - i % 4 : i % 4;
            if (putchar((int)((date >> (8 * byte)) & 0xff)) == EOF) return 6;
        }
        return 0;
    }
    /* device_time_time_t_to_mac: Mac epoch plus the device timezone. */
    /* device_time_time_t_to_mac followed by the writer's 32-bit field. */
    if (strcmp(argv[1], "photo_timestamp_custom") == 0) {
        long long seconds;
        int shift;
        uint64_t value;
        if (scanf("%lld %d", &seconds, &shift) != 2) return 2;
        value = seconds == 0 ? 0 : (uint64_t)seconds + 2082844800ULL + (int64_t)shift;
        printf("%u", (unsigned int)(uint32_t)value);
        return 0;
    }
    if (strcmp(argv[1], "photo_timestamp") == 0) {
        int generation, raw, shift, adjusted;
        if (scanf("%d %d", &generation, &raw) != 2) return 2;
        if (generation == 4) {
            adjusted = raw - 25;
            shift = (adjusted >> 1) * 3600;
            if (adjusted & 1) shift += 3600;
        } else {
            shift = raw * 60 - 8 * 3600;
        }
        printf("%lld", (long long)(1700000000LL + 2082844800LL + shift));
        return 0;
    }
    if (strcmp(argv[1], "photobe_filename") == 0) return big_endian_photo_filename();
    if (strcmp(argv[1], "photobe_full") == 0) return big_endian_photo_database();
    if (strcmp(argv[1], "photoids") == 0) {
        int i, photo_id = 0x40, previous = 0x64, album_id = previous + 2;
        const int members[] = {2, 2, 1};
        for (i = 0; i < 2; i++) printf("%d ", photo_id++);
        for (i = 0; i < 3; i++) {
            printf("%d %d ", album_id++, previous++);
            if (i != 0) previous += members[i];
        }
        return 0;
    }
    if (strcmp(argv[1], "collate") == 0) return glib_collation();
    /* itdb_thumb_ipod_to_pixbufs walks the parser's prepended list, then
       prepends each successful decode to the returned list. */
    if (strcmp(argv[1], "stored_preview_order") == 0) {
        char readable[65];
        unsigned char previews[64];
        size_t i, first = sizeof(previews);
        if (scanf("%64s", readable) != 1) return 2;
        for (i = strlen(readable); i > 0; --i) {
            if (readable[i - 1] == '1') previews[--first] = (unsigned char)(i - 1);
        }
        return fwrite(previews + first, 1, sizeof(previews) - first, stdout)
            == sizeof(previews) - first ? 0 : 6;
    }
    if (strncmp(argv[1], "i420", 4) == 0 || strncmp(argv[1], "uyvy", 4) == 0) return yuv_pixels(argv[1]);
    if (strncmp(argv[1], "888", 3) == 0) return rgb888_pixels(argv[1]);
    if (strcmp(argv[1], "fit") == 0 || strcmp(argv[1], "crop") == 0 ||
        strcmp(argv[1], "native_file") == 0 || strcmp(argv[1], "native_memory") == 0 ||
        strcmp(argv[1], "sized_file") == 0 || strcmp(argv[1], "sized_memory") == 0)
        return gdk_decode_scale(argv[1]);
    if (strcmp(argv[1], "geometry") == 0) { scale_plan(400,100,100,100,0); scale_plan(400,100,100,100,1); scale_plan(3,2,2,2,1); return 0; }
    if (strncmp(argv[1], "rotate", 6) == 0) return gdk_rotation(argv[1]);
    if (strncmp(argv[1], "rec555", 6) == 0) return recursive_pixels(argv[1]);
    return packed_pixels(argv[1]);
}
