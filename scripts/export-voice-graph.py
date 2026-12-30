#!/usr/bin/env python3
"""Writes src-tauri/src/lyrics/transcribe/voice.onnx.gz: how the voice model
(HTDemucs v4) computes, without its weights.

Platter runs the model on a computer without a graphics card from this file
and the same weights file the graphics card uses (voice.rs has its address).
Every weight is left out and named as in that file, with .data after it
(the runtime only takes names like that). The Fourier transforms
are done by Platter, and only the singing comes out.

Only needed when the model changes:
  pip install torch demucs onnx safetensors
  python scripts/export-voice-graph.py htdemucs.safetensors src-tauri/src/lyrics/transcribe/voice.onnx.gz
"""

import gzip
import json
import os
import sys
import tempfile
from fractions import Fraction

import onnx
import torch
from demucs.htdemucs import HTDemucs
from safetensors import safe_open

FRAMES, SAMPLES = 336, 343_980


class Voice(torch.nn.Module):
    """The model with the spectrogram as an input and as an output."""

    def __init__(self, m):
        super().__init__()
        self.m = m
        m._spec = lambda mix: self.mag
        m._magnitude = lambda z: z
        m._mask = lambda z, x: x
        m._ispec = self.keep

    def keep(self, z, length):
        self.freq = z
        return torch.zeros(())

    def forward(self, mix, mag):
        self.mag = mag
        time = self.m(mix)
        i = self.m.sources.index("vocals")
        return self.freq[:, i], time[:, i]


def main(weights, out):
    f = safe_open(weights, "pt")
    (sig,) = {k.split(".", 1)[0] for k in f.keys()}
    kw = json.loads(f.metadata()[sig])["kwargs"]
    kw["segment"] = Fraction(kw["segment"]["numerator"], kw["segment"]["denominator"])
    m = HTDemucs(**kw)
    m.load_state_dict({k.split(".", 1)[1]: f.get_tensor(k).float() for k in f.keys()}, strict=True)
    voice = Voice(m.eval()).eval()
    torch.manual_seed(0)
    example = (torch.randn(1, 2, SAMPLES) * 0.1, torch.randn(1, 4, 2048, FRAMES))
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "voice.onnx")
        torch.onnx.export(voice, example, path, input_names=["mix", "mag"], output_names=["freq", "time"],
                          opset_version=18, dynamo=False, do_constant_folding=False)
        model = onnx.load(path)
    g = model.graph
    known = set(f.keys())
    for w in g.initializer:
        name = sig + "." + w.name.removeprefix("m.")
        assert name in known, f"{w.name} isn't in the weights file"
        n = len(w.raw_data)
        w.ClearField("raw_data")
        w.data_location = onnx.TensorProto.EXTERNAL
        for k, v in (("location", name + ".data"), ("offset", "0"), ("length", str(n))):
            e = w.external_data.add()
            e.key, e.value = k, v
    for n in g.node:
        n.ClearField("doc_string")
    g.ClearField("value_info")
    with open(out, "wb") as o:
        o.write(gzip.compress(model.SerializeToString(), 9, mtime=0))
    print(f"{out}: {os.path.getsize(out)} bytes, {len(g.initializer)} weights left out")


if __name__ == "__main__":
    main(*sys.argv[1:3])
