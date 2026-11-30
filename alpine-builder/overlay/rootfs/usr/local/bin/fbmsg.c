/* Render live boot/Wi-Fi/SSH status lines onto SM-R800 /dev/fb0 (360x360 XRGB). */
#include <fcntl.h>
#include <linux/fb.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

static const uint8_t *glyph_5x7(char raw)
{
    char c = (raw >= 'a' && raw <= 'z') ? (char)(raw - 32) : raw;
    static const uint8_t zero[7]  = {0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E};
    static const uint8_t one[7]   = {0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E};
    static const uint8_t two[7]   = {0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F};
    static const uint8_t three[7] = {0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E};
    static const uint8_t four[7]  = {0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02};
    static const uint8_t five[7]  = {0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E};
    static const uint8_t six[7]   = {0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E};
    static const uint8_t seven[7] = {0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08};
    static const uint8_t eight[7] = {0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E};
    static const uint8_t nine[7]  = {0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C};

    static const uint8_t gA[7] = {0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11};
    static const uint8_t gB[7] = {0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E};
    static const uint8_t gC[7] = {0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E};
    static const uint8_t gD[7] = {0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C};
    static const uint8_t gE[7] = {0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F};
    static const uint8_t gF[7] = {0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10};
    static const uint8_t gG[7] = {0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F};
    static const uint8_t gH[7] = {0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11};
    static const uint8_t gI[7] = {0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E};
    static const uint8_t gJ[7] = {0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C};
    static const uint8_t gK[7] = {0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11};
    static const uint8_t gL[7] = {0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F};
    static const uint8_t gM[7] = {0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11};
    static const uint8_t gN[7] = {0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11};
    static const uint8_t gO[7] = {0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E};
    static const uint8_t gP[7] = {0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10};
    static const uint8_t gQ[7] = {0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D};
    static const uint8_t gR[7] = {0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11};
    static const uint8_t gS[7] = {0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E};
    static const uint8_t gT[7] = {0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04};
    static const uint8_t gU[7] = {0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E};
    static const uint8_t gV[7] = {0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04};
    static const uint8_t gW[7] = {0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11};
    static const uint8_t gX[7] = {0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11};
    static const uint8_t gY[7] = {0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04};
    static const uint8_t gZ[7] = {0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F};

    static const uint8_t colon[7]  = {0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00};
    static const uint8_t dot[7]    = {0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C};
    static const uint8_t dash[7]   = {0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00};
    static const uint8_t slash[7]  = {0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10};
    static const uint8_t under[7]  = {0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F};
    static const uint8_t eq[7]     = {0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00};
    static const uint8_t lparen[7] = {0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02};
    static const uint8_t rparen[7] = {0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08};
    static const uint8_t bang[7]   = {0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04};
    static const uint8_t quest[7]  = {0x0E, 0x11, 0x01, 0x06, 0x04, 0x00, 0x04};
    static const uint8_t plus[7]   = {0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00};
    static const uint8_t comma[7]  = {0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x08};
    static const uint8_t blank[7]  = {0, 0, 0, 0, 0, 0, 0};

    switch (c) {
    case '0': return zero;   case '1': return one;   case '2': return two;
    case '3': return three;  case '4': return four;  case '5': return five;
    case '6': return six;    case '7': return seven; case '8': return eight;
    case '9': return nine;
    case 'A': return gA; case 'B': return gB; case 'C': return gC; case 'D': return gD;
    case 'E': return gE; case 'F': return gF; case 'G': return gG; case 'H': return gH;
    case 'I': return gI; case 'J': return gJ; case 'K': return gK; case 'L': return gL;
    case 'M': return gM; case 'N': return gN; case 'O': return gO; case 'P': return gP;
    case 'Q': return gQ; case 'R': return gR; case 'S': return gS; case 'T': return gT;
    case 'U': return gU; case 'V': return gV; case 'W': return gW; case 'X': return gX;
    case 'Y': return gY; case 'Z': return gZ;
    case ':': return colon;  case '.': return dot;   case '-': return dash;
    case '/': return slash;  case '_': return under; case '=': return eq;
    case '(': return lparen; case ')': return rparen;
    case '!': return bang;   case '?': return quest; case '+': return plus;
    case ',': return comma;
    default:  return blank;
    }
}

static void draw_line(uint32_t *fb, uint32_t line_px, int w, int h,
                      int y0, const char *s, uint32_t color)
{
    const int scale = 2;
    const int char_w = 6 * scale;
    int len = (int)strlen(s);
    if (len > 22) len = 22;
    int start_x = (w - len * char_w) / 2;

    for (int ci = 0; ci < len; ci++) {
        const uint8_t *rows = glyph_5x7(s[ci]);
        int ox = start_x + ci * char_w;
        for (int ry = 0; ry < 7; ry++) {
            uint8_t bits = rows[ry];
            for (int rx = 0; rx < 5; rx++) {
                if (((bits >> (4 - rx)) & 1) == 0) continue;
                for (int sy = 0; sy < scale; sy++) {
                    int y = y0 + ry * scale + sy;
                    if (y < 0 || y >= h) continue;
                    for (int sx = 0; sx < scale; sx++) {
                        int x = ox + rx * scale + sx;
                        if (x >= 0 && x < w) {
                            fb[(uint32_t)y * line_px + (uint32_t)x] = color;
                        }
                    }
                }
            }
        }
    }
}

int main(int argc, char **argv)
{
    int fd = open("/dev/fb0", O_RDWR);
    if (fd < 0) return 1;

    struct fb_var_screeninfo var;
    struct fb_fix_screeninfo fix;
    if (ioctl(fd, FBIOGET_VSCREENINFO, &var) < 0 ||
        ioctl(fd, FBIOGET_FSCREENINFO, &fix) < 0 ||
        var.bits_per_pixel != 32 || fix.smem_len == 0) {
        close(fd);
        return 1;
    }

    uint32_t *fb = mmap(NULL, fix.smem_len, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (fb == MAP_FAILED) {
        close(fd);
        return 1;
    }

    uint32_t line_px = fix.line_length / 4;
    int w = (int)var.xres;
    int h = (int)var.yres;

    for (int y = 0; y < h; y++) {
        uint32_t *row = fb + (uint32_t)y * line_px;
        for (int x = 0; x < w; x++) row[x] = 0xFF000000U;
    }

    int max_lines = argc - 1;
    if (max_lines > 11) max_lines = 11;
    for (int i = 0; i < max_lines; i++) {
        const char *msg = argv[i + 1];
        uint32_t col = 0xFFF2F2F7U;
        if (msg[0] && msg[1] == ':') {
            if (msg[0] == 'G') { col = 0xFF4CD964U; msg += 2; }
            else if (msg[0] == 'Y') { col = 0xFFFFCC00U; msg += 2; }
            else if (msg[0] == 'R') { col = 0xFFFF453AU; msg += 2; }
            else if (msg[0] == 'C') { col = 0xFF50C8FFU; msg += 2; }
        }
        draw_line(fb, line_px, w, h, 68 + i * 20, msg, col);
    }

    var.yoffset = 0;
    ioctl(fd, FBIOPAN_DISPLAY, &var);
    munmap(fb, fix.smem_len);
    close(fd);
    return 0;
}
