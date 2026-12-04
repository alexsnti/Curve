#!/usr/bin/env python3
"""Converts a spektrafilm paper profile into a Curve paper file.

spektrafilm (Andrea Volpato, https://github.com/andreavolpato/spektrafilm)
publishes spectral print-paper profiles digitized from the manufacturers'
datasheets, under CC BY-SA 4.0. Curve's print model is parametric (one
characteristic curve per layer and a 3x3 dye matrix), so this tool fits that
model to a profile:

1. Dye matrix. The print is rendered spectrally for many dye amounts:
   density(lambda) = sum_j a_j * dye_j(lambda) + base(lambda), viewed under a
   5003 K illuminant, through the CIE 1931 observer (multi-lobe analytic fit
   of Wyman, Sloan and Shirley, 2013), into linear sRGB, relative to the
   paper white. M is the mean Jacobian of the sRGB channel densities over
   the dye amounts along the neutral axis (print densities 0.3 to 1.5); its
   diagonal is moved into the layers (unit diagonal, as Curve expects).
2. Layer curves. Each layer's curve (dye amount over log10 exposure) is
   fitted with Curve's ramp (gamma, d_max, mid, toe, shoulder).
3. Neutral balance. Curve balances the negative on its green layer, so the
   red and blue layers are rescaled along log-exposure until a gray prints
   gray over the midtones (see balance_neutral); mids are made relative to
   the green layer.

The output is a derivative of the profile: it stays CC BY-SA 4.0 and carries
the attribution in its "source" and "license" fields.

Usage: spektrafilm_paper.py PROFILE.json --id ID --out PAPER.json
Needs numpy and scipy.
"""

import argparse
import json
import sys

import numpy as np
from scipy.optimize import least_squares


def lobe(x, mu, s1, s2):
    s = np.where(x < mu, s1, s2)
    return np.exp(-0.5 * ((x - mu) / s) ** 2)


def cie1931(wl):
    """CIE 1931 2-degree observer, analytic multi-lobe fit (Wyman et al. 2013)."""
    x = (1.056 * lobe(wl, 599.8, 37.9, 31.0) + 0.362 * lobe(wl, 442.0, 16.0, 26.7)
         - 0.065 * lobe(wl, 501.1, 20.4, 26.2))
    y = 0.821 * lobe(wl, 568.8, 46.9, 40.5) + 0.286 * lobe(wl, 530.9, 16.3, 31.1)
    z = 1.217 * lobe(wl, 437.0, 11.8, 36.0) + 0.681 * lobe(wl, 459.0, 26.0, 13.8)
    return np.stack([x, y, z], 1)


def planck(wl_nm, t):
    wl = wl_nm * 1e-9
    return 1.0 / (wl ** 5 * (np.exp(1.4387769e-2 / (wl * t)) - 1.0))


XYZ_TO_SRGB = np.array([
    [3.2404542, -1.5371385, -0.4985314],
    [-0.9692660, 1.8760108, 0.0415560],
    [0.0556434, -0.2040259, 1.0572252],
])


def softplus(x, w):
    if w <= 1e-6:
        return np.maximum(x, 0.0)
    z = np.clip(x / w, None, 40.0)
    return np.where(x / w > 20.0, x, w * np.log1p(np.exp(z)))


def ramp(x, toe, shoulder):
    """Same as curve_core::print::ramp."""
    def soft_min1(g):
        return g - softplus(g - 1.0, shoulder)
    lo = soft_min1(0.0)
    g = softplus(x + 0.5, toe)
    return np.clip((soft_min1(g) - lo) / (1.0 - lo), 0.0, 1.0)


def layer_response(p, log_e):
    gamma, d_max, mid, toe, shoulder = p
    return d_max * ramp(gamma * (log_e - mid) / d_max, toe, shoulder)


def fit_dyes(wl, dyes, base):
    """3x3 matrix of channel densities per unit dye amount.

    A 3x3 matrix cannot hold the spectral mixing over the whole gamut, so it
    is fitted where prints spend most of their pixels: around the neutral
    axis. For neutral prints of density 0.3 to 1.5 the Jacobian of the
    channel densities over the dye amounts is measured, and averaged.
    Returns the matrix and the spread of the Jacobians along the axis (how
    far the mixing is from linear)."""
    light = planck(wl, 5003.0)[:, None] * cie1931(wl)  # (n, 3) XYZ weights

    def rgb(density):
        xyz = (10.0 ** -density) @ light
        return xyz @ XYZ_TO_SRGB.T

    white = rgb(base)

    def channel_density(a):
        out = rgb(base + dyes @ a) / white
        return -np.log10(np.clip(out, 1e-6, None))

    def jacobian(a, h=1e-3):
        j = np.zeros((3, 3))
        for k in range(3):
            e = np.zeros(3)
            e[k] = h
            j[:, k] = (channel_density(a + e) - channel_density(a - e)) / (2 * h)
        return j

    jacs = []
    a = np.full(3, 0.2)
    for target in np.linspace(0.3, 1.5, 7):
        # dye amounts printing a neutral of this channel density (Newton)
        for _ in range(30):
            r = channel_density(a) - target
            a = np.clip(a - np.linalg.solve(jacobian(a), r), 0.0, None)
        jacs.append(jacobian(a))
    jacs = np.array(jacs)
    m = np.clip(jacs.mean(0), 0.0, None)
    spread = float(np.abs(jacs - jacs.mean(0)).max())
    return m, spread


def fit_layer(log_e, curve, gamma_max):
    """Curve's ramp fitted to one layer's characteristic curve (gamma at
    most `gamma_max`, the bound Curve accepts once scaled)."""
    top = np.nanmax(curve)
    ok = np.isfinite(curve)
    le, c = log_e[ok], curve[ok]
    half = le[np.argmin(np.abs(c - top / 2))]
    slope = np.max(np.gradient(c, le))
    p0 = [min(slope, 0.9 * gamma_max), top, half, 0.08, 0.12]
    # weight the useful range (toe to shoulder) and a margin around it
    keep = (c > 0.002 * top) | (le > half)
    le, c = le[keep], c[keep]
    res = least_squares(
        lambda p: layer_response(p, le) - c,
        p0,
        bounds=([0.1, 0.3, -3.0, 0.0, 0.0], [gamma_max, 4.0, 3.0, 1.0, 1.0]),
    )
    rms = float(np.sqrt(np.mean(res.fun ** 2)))
    return res.x, rms


def inverse_layer(p, a):
    """Log-exposure giving dye amount a (bisection, a inside the curve)."""
    lo, hi = -10.0, 10.0
    for _ in range(80):
        mid = 0.5 * (lo + hi)
        if layer_response(p, np.array([mid]))[0] < a:
            lo = mid
        else:
            hi = mid
    return 0.5 * (lo + hi)


def balance_neutral(layers, dyes_unit):
    """Rescales the red and blue layers along log-exposure so a gray prints
    gray over the midtones when the three negative layers have the same
    contrast (Curve balances the negative on its green layer). In a lab the
    negative's printing densities do this; Curve's scanner densities cannot.
    For neutral print densities 0.3 to 1.5, the log-exposure each layer
    needs is regressed on the green one: logE_c = k * logE_g + b; then
    gamma_c *= k and mid_c = (mid_c - b) / k. Returns the new layers and k."""
    inv = np.linalg.inv(dyes_unit)
    logs = []
    for t in np.linspace(0.3, 1.5, 13):
        a = inv @ np.full(3, t)
        logs.append([inverse_layer(layers[c], a[c]) for c in range(3)])
    logs = np.array(logs)
    out, ks = [], []
    for c in range(3):
        k, b = np.polyfit(logs[:, 1], logs[:, c], 1)
        gamma, d_max, mid, toe, shoulder = layers[c]
        out.append(np.array([gamma * k, d_max, (mid - b) / k, toe, shoulder]))
        ks.append(float(k))
    return out, ks


def convert(profile, paper_id):
    info, data, meta = profile["info"], profile["data"], profile["metadata"]
    wl = np.array(data["wavelengths"], float)
    dyes = np.nan_to_num(np.array(data["channel_density"], float))
    base = np.nan_to_num(np.array(data["base_density"], float))
    log_e = np.array(data["log_exposure"], float)
    curves = np.array(data["density_curves"], float)

    m, spread = fit_dyes(wl, dyes, base)
    # unit diagonal: a'_j = m_jj * a_j (applied after the curve fits)
    diag = np.diag(m).copy()
    layers, rms = [], []
    for j in range(3):
        p, e = fit_layer(log_e, curves[:, j], 10.0 / diag[j])
        layers.append(p)
        rms.append(e)
    dyes_unit = m / diag[None, :]
    layers = [
        np.array([g * diag[j], d * diag[j], mid, toe, sh])
        for j, (g, d, mid, toe, sh) in enumerate(layers)
    ]
    layers, balance = balance_neutral(layers, dyes_unit)
    mid_g = layers[1][2]
    out_layers = []
    for j, (gamma, d_max, mid, toe, shoulder) in enumerate(layers):
        if not 0.1 <= gamma <= 10.0:
            sys.exit(f"{paper_id}: layer {j} gamma {gamma:.2f} out of Curve's range")
        out_layers.append({
            "gamma": round(float(gamma), 5),
            "d_max": round(float(d_max), 5),
            "mid": round(float(mid - mid_g), 5),
            "toe": round(float(toe), 5),
            "shoulder": round(float(shoulder), 5),
        })
    paper = {
        "id": paper_id,
        "name": info["name"],
        "source": (
            f"Derived from the spektrafilm profile '{info['stock']}' "
            f"(version {meta.get('version', '?')}) by Andrea Volpato, "
            "https://github.com/andreavolpato/spektrafilm. "
            "Modified: fitted to Curve's parametric print model by "
            "tools/spektrafilm_paper.py (see papers/CHANGELOG.txt)."
        ),
        "license": "CC BY-SA 4.0, see papers/SPEKTRAFILM_LICENSE.txt",
        "layers": out_layers,
        "dyes": [[round(float(v), 5) for v in row] for row in dyes_unit],
    }
    report = {
        "curve_fit_rms": [round(e, 4) for e in rms],
        "dye_jacobian_spread": round(spread, 4),
        "dye_diagonal": [round(float(v), 4) for v in diag],
        "neutral_balance_k": [round(v, 4) for v in balance],
    }
    return paper, report


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("profile")
    ap.add_argument("--id", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    with open(args.profile) as f:
        profile = json.load(f)
    if profile["info"].get("stage") != "printing":
        sys.exit(f"{args.profile}: not a print stock")
    paper, report = convert(profile, args.id)
    with open(args.out, "w") as f:
        json.dump(paper, f, indent=2)
        f.write("\n")
    print(f"{args.id}: {json.dumps(report)}")


if __name__ == "__main__":
    main()
