// OpenCL kernels of the analysis, from Pixel Sorter AI (same results as the processor path, bit for bit).
#define F0298 2446
#define F0390 3196
#define F0541 4433
#define F0765 6270
#define F0899 7373
#define F1175 9633
#define F1501 12299
#define F1847 15137
#define F1961 16069
#define F2053 16819
#define F2562 20995
#define F3072 25172

int clampb(int v) { return v < 0 ? 0 : (v > 255 ? 255 : v); }

void ipass(int i0, int i1, int i2, int i3, int i4, int i5, int i6, int i7, int* o, int shift)
{
    int z2 = i2, z3 = i6;
    int z1 = (z2 + z3) * F0541;
    int tmp2 = z1 + z3 * (-F1847);
    int tmp3 = z1 + z2 * F0765;
    int tmp0 = (i0 + i4) << 13, tmp1 = (i0 - i4) << 13;
    int tmp10 = tmp0 + tmp3, tmp13 = tmp0 - tmp3, tmp11 = tmp1 + tmp2, tmp12 = tmp1 - tmp2;
    tmp0 = i7; tmp1 = i5; tmp2 = i3; tmp3 = i1;
    z1 = tmp0 + tmp3; z2 = tmp1 + tmp2; z3 = tmp0 + tmp2;
    int z4 = tmp1 + tmp3, z5 = (z3 + z4) * F1175;
    tmp0 *= F0298; tmp1 *= F2053; tmp2 *= F3072; tmp3 *= F1501;
    z1 *= -F0899; z2 *= -F2562; z3 *= -F1961; z4 *= -F0390;
    z3 += z5; z4 += z5;
    tmp0 += z1 + z3; tmp1 += z2 + z4; tmp2 += z2 + z3; tmp3 += z1 + z4;
    int rnd = 1 << (shift - 1);
    o[0] = (tmp10 + tmp3 + rnd) >> shift;
    o[7] = (tmp10 - tmp3 + rnd) >> shift;
    o[1] = (tmp11 + tmp2 + rnd) >> shift;
    o[6] = (tmp11 - tmp2 + rnd) >> shift;
    o[2] = (tmp12 + tmp1 + rnd) >> shift;
    o[5] = (tmp12 - tmp1 + rnd) >> shift;
    o[3] = (tmp13 + tmp0 + rnd) >> shift;
    o[4] = (tmp13 - tmp0 + rnd) >> shift;
}

__kernel void idct(__global const short* coef, __global const ushort* q, __global uchar* plane, int bw, int nblocks, int stride)
{
    int b = get_global_id(0);
    if (b >= nblocks) return;
    int bx = b % bw, by = b / bw, off = b * 64;
    int ws[64];
    int o[8];
    for (int c = 0; c < 8; c++)
    {
        ipass(coef[off + c] * q[c], coef[off + 8 + c] * q[8 + c], coef[off + 16 + c] * q[16 + c], coef[off + 24 + c] * q[24 + c],
              coef[off + 32 + c] * q[32 + c], coef[off + 40 + c] * q[40 + c], coef[off + 48 + c] * q[48 + c], coef[off + 56 + c] * q[56 + c], o, 11);
        for (int r = 0; r < 8; r++) ws[r * 8 + c] = o[r];
    }
    for (int r = 0; r < 8; r++)
    {
        ipass(ws[r * 8], ws[r * 8 + 1], ws[r * 8 + 2], ws[r * 8 + 3], ws[r * 8 + 4], ws[r * 8 + 5], ws[r * 8 + 6], ws[r * 8 + 7], o, 18);
        long p = (long)(by * 8 + r) * stride + bx * 8;
        for (int c = 0; c < 8; c++) plane[p + c] = (uchar)clampb(o[c] + 128);
    }
}

// Same as idct, but the AC coefficients come as signed bytes (slot 0 of each block unused) and the DC values separately.
__kernel void idct8(__global const char* coef, __global const short* dc, __global const ushort* q, __global uchar* plane, int bw, int nblocks, int stride)
{
    int b = get_global_id(0);
    if (b >= nblocks) return;
    int bx = b % bw, by = b / bw, off = b * 64;
    int ws[64];
    int o[8];
    for (int c = 0; c < 8; c++)
    {
        int c0 = c == 0 ? dc[b] : (int)coef[off + c];
        ipass(c0 * q[c], coef[off + 8 + c] * q[8 + c], coef[off + 16 + c] * q[16 + c], coef[off + 24 + c] * q[24 + c],
              coef[off + 32 + c] * q[32 + c], coef[off + 40 + c] * q[40 + c], coef[off + 48 + c] * q[48 + c], coef[off + 56 + c] * q[56 + c], o, 11);
        for (int r = 0; r < 8; r++) ws[r * 8 + c] = o[r];
    }
    for (int r = 0; r < 8; r++)
    {
        ipass(ws[r * 8], ws[r * 8 + 1], ws[r * 8 + 2], ws[r * 8 + 3], ws[r * 8 + 4], ws[r * 8 + 5], ws[r * 8 + 6], ws[r * 8 + 7], o, 18);
        long p = (long)(by * 8 + r) * stride + bx * 8;
        for (int c = 0; c < 8; c++) plane[p + c] = (uchar)clampb(o[c] + 128);
    }
}

int ups(__global const uchar* src, int stride, int H, int V, int sw, int sh, int hmax, int vmax, int x, int y)
{
    if (H == hmax && V == vmax) return src[(long)y * stride + x];
    int ex = (hmax % H == 0 && vmax % V == 0);
    int fx = hmax / H, fy = vmax / V;
    if (ex && fx == 2 && fy == 1)
    {
        int sy = y; if (sy >= sh) sy = sh - 1;
        long rb = (long)sy * stride;
        int sx = x >> 1; if (sx >= sw) sx = sw - 1;
        int v = src[rb + sx] * 3;
        if ((x & 1) == 0) return sx == 0 ? src[rb + sx] : (v + src[rb + sx - 1] + 1) >> 2;
        return sx == sw - 1 ? src[rb + sx] : (v + src[rb + sx + 1] + 2) >> 2;
    }
    if (ex && fx == 2 && fy == 2)
    {
        int sy = y >> 1; if (sy >= sh) sy = sh - 1;
        int oy = (y & 1) == 0 ? sy - 1 : sy + 1;
        if (oy < 0) oy = 0; if (oy >= sh) oy = sh - 1;
        long rb = (long)sy * stride, ro = (long)oy * stride;
        int sx = x >> 1; if (sx >= sw) sx = sw - 1;
        int t = src[rb + sx] * 3 + src[ro + sx];
        if ((x & 1) == 0)
        {
            if (sx == 0) return (t * 4 + 8) >> 4;
            int tl = src[rb + sx - 1] * 3 + src[ro + sx - 1];
            return (t * 3 + tl + 8) >> 4;
        }
        if (sx == sw - 1) return (t * 4 + 7) >> 4;
        int tr = src[rb + sx + 1] * 3 + src[ro + sx + 1];
        return (t * 3 + tr + 7) >> 4;
    }
    if (ex && fx == 1 && fy == 2)
    {
        int sy = y >> 1; if (sy >= sh) sy = sh - 1;
        int oy = (y & 1) == 0 ? sy - 1 : sy + 1;
        if (oy < 0) oy = 0; if (oy >= sh) oy = sh - 1;
        int bias = (y & 1) == 0 ? 1 : 2;
        return (src[(long)sy * stride + x] * 3 + src[(long)oy * stride + x] + bias) >> 2;
    }
    int sy2 = min(sh - 1, y * V / vmax);
    return src[(long)sy2 * stride + min(sw - 1, x * H / hmax)];
}

// P: 3 components x (H, V, stride, SW, SH), then hmax, vmax, w, h, mode, orient
// Writes the gray picture (already rotated) directly; the colour picture itself is not needed any more.
__kernel void color(__global const uchar* p0, __global const uchar* p1, __global const uchar* p2, __global const int* P, __global uchar* gray)
{
    int x = get_global_id(0), y = get_global_id(1);
    int hmax = P[15], vmax = P[16], w = P[17], h = P[18], mode = P[19], o = P[20];
    if (x >= w || y >= h) return;
    int a = ups(p0, P[2], P[0], P[1], P[3], P[4], hmax, vmax, x, y);
    int r, g, b;
    if (mode == 0) { r = g = b = a; }
    else
    {
        int c1 = ups(p1, P[7], P[5], P[6], P[8], P[9], hmax, vmax, x, y);
        int c2 = ups(p2, P[12], P[10], P[11], P[13], P[14], hmax, vmax, x, y);
        if (mode == 1) { r = a; g = c1; b = c2; }
        else
        {
            int cb = c1 - 128, cr = c2 - 128;
            b = clampb(a + ((116130 * cb + 32768) >> 16));
            g = clampb(a + ((-22554 * cb + 32768 + -46802 * cr) >> 16));
            r = clampb(a + ((91881 * cr + 32768) >> 16));
        }
    }
    int nw = o >= 5 ? h : w, dx, dy;
    switch (o)
    {
        case 2: dx = w - 1 - x; dy = y; break;
        case 3: dx = w - 1 - x; dy = h - 1 - y; break;
        case 4: dx = x; dy = h - 1 - y; break;
        case 5: dx = y; dy = x; break;
        case 6: dx = h - 1 - y; dy = x; break;
        case 7: dx = h - 1 - y; dy = w - 1 - x; break;
        case 8: dx = y; dy = w - 1 - x; break;
        default: dx = x; dy = y; break;
    }
    gray[(long)dy * nw + dx] = (uchar)((299 * r + 587 * g + 114 * b) / 1000);
}

#define SEGW 256
#define SEGV 128
#define STR (11 + HC)

// Horizontal statistics: one work item per segment of 256 pixels of a row. Writes per segment
// [sum of squared differences at distance 1, at distance 4, 8 sums of absolute differences per column phase, HC cell sums].
__kernel void hstat(__global const uchar* gray, int w, int h, int nseg, __global long* outp)
{
    int sx = get_global_id(0), y = get_global_id(1);
    if (sx >= nseg || y >= h) return;
    int x0 = sx * SEGW, x1 = min(w, x0 + SEGW);
    __global const uchar* row = gray + (long)y * w;
    long cs[HC];
    for (int i = 0; i < HC; i++) cs[i] = 0;
    long h1 = 0, h4 = 0, h2 = 0, run = 0;
    long ph0 = 0, ph1 = 0, ph2 = 0, ph3 = 0, ph4 = 0, ph5 = 0, ph6 = 0, ph7 = 0;
    int cc = (int)((long)x0 * HC / w);
    long nb = ((long)(cc + 1) * w + HC - 1) / HC;   // first x of the next cell
    for (int xb = x0; xb < x1; xb += 8)
    {
        #pragma unroll
        for (int k = 0; k < 8; k++)
        {
            int x = xb + k;
            if (x < x1)
            {
                if (x >= nb) { cs[cc] += run; run = 0; while (x >= nb) { cc++; nb = ((long)(cc + 1) * w + HC - 1) / HC; } }
                int cur = row[x];
                run += cur;
                if (x >= 1)
                {
                    int d = cur - row[x - 1];
                    h1 += d * d;
                    long ad = d < 0 ? -d : d;
                    if (k == 0) ph0 += ad; else if (k == 1) ph1 += ad; else if (k == 2) ph2 += ad; else if (k == 3) ph3 += ad;
                    else if (k == 4) ph4 += ad; else if (k == 5) ph5 += ad; else if (k == 6) ph6 += ad; else ph7 += ad;
                }
                if (x >= 2) { int e2 = cur - row[x - 2]; h2 += e2 * e2; }
                if (x >= 4) { int e = cur - row[x - 4]; h4 += e * e; }
            }
        }
    }
    cs[cc] += run;
    long o = ((long)y * nseg + sx) * STR;
    outp[o] = h1; outp[o + 1] = h4;
    outp[o + 2] = ph0; outp[o + 3] = ph1; outp[o + 4] = ph2; outp[o + 5] = ph3; outp[o + 6] = ph4; outp[o + 7] = ph5; outp[o + 8] = ph6; outp[o + 9] = ph7;
    outp[o + 10] = h2;
    for (int i = 0; i < HC; i++) outp[o + 11 + i] = cs[i];
}

// Sums the gray cell columns over the rows of each cell row.
__kernel void hred_cells(__global const long* hout, int h, int nseg, __global long* cell)
{
    int t = get_global_id(0);
    if (t >= HR * HC) return;
    int r = t / HC, c = t % HC;
    long y0 = ((long)r * h + HR - 1) / HR, y1 = ((long)(r + 1) * h + HR - 1) / HR;
    long s = 0;
    for (long y = y0; y < y1; y++)
        for (int sx = 0; sx < nseg; sx++) s += hout[(y * nseg + sx) * STR + 11 + c];
    cell[t] = s;
}

// Sums the 10 statistics over chunks of 64 rows.
__kernel void hred_stats(__global const long* hout, int h, int nseg, __global long* st)
{
    int k = get_global_id(0), ch = get_global_id(1);
    int ya = ch * 64;
    if (k >= 11 || ya >= h) return;
    int yb = min(h, ya + 64);
    long s = 0;
    for (int y = ya; y < yb; y++)
        for (int sx = 0; sx < nseg; sx++) s += hout[((long)y * nseg + sx) * STR + k];
    st[ch * 11 + k] = s;
}

// Vertical statistics: a work group of 64 columns handles a segment of 128 rows and adds its columns up in local memory.
__kernel void vstat(__global const uchar* gray, int w, int h, __global long* outp, int ngx)
{
    __local long sh[64 * 11];
    int lx = get_local_id(0), x = get_global_id(0), xg = get_group_id(0), sy = get_group_id(1);
    long v1 = 0, v4 = 0, v2 = 0;
    long ph0 = 0, ph1 = 0, ph2 = 0, ph3 = 0, ph4 = 0, ph5 = 0, ph6 = 0, ph7 = 0;
    if (x < w)
    {
        int y0 = sy * SEGV, y1 = min(h, y0 + SEGV);
        for (int yb = y0; yb < y1; yb += 8)
        {
            #pragma unroll
            for (int k = 0; k < 8; k++)
            {
                int y = yb + k;
                if (y < y1)
                {
                    int cur = gray[(long)y * w + x];
                    if (y >= 1)
                    {
                        int d = cur - gray[(long)(y - 1) * w + x];
                        v1 += d * d;
                        long ad = d < 0 ? -d : d;
                        if (k == 0) ph0 += ad; else if (k == 1) ph1 += ad; else if (k == 2) ph2 += ad; else if (k == 3) ph3 += ad;
                        else if (k == 4) ph4 += ad; else if (k == 5) ph5 += ad; else if (k == 6) ph6 += ad; else ph7 += ad;
                    }
                    if (y >= 2) { int e2 = cur - gray[(long)(y - 2) * w + x]; v2 += e2 * e2; }
                    if (y >= 4) { int e = cur - gray[(long)(y - 4) * w + x]; v4 += e * e; }
                }
            }
        }
    }
    sh[lx * 11] = v1; sh[lx * 11 + 1] = v4;
    sh[lx * 11 + 2] = ph0; sh[lx * 11 + 3] = ph1; sh[lx * 11 + 4] = ph2; sh[lx * 11 + 5] = ph3;
    sh[lx * 11 + 6] = ph4; sh[lx * 11 + 7] = ph5; sh[lx * 11 + 8] = ph6; sh[lx * 11 + 9] = ph7; sh[lx * 11 + 10] = v2;
    barrier(CLK_LOCAL_MEM_FENCE);
    if (lx < 11)
    {
        long s = 0;
        for (int i = 0; i < 64; i++) s += sh[i * 11 + lx];
        outp[((long)sy * ngx + xg) * 11 + lx] = s;
    }
}
