import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

import {
  extractHlsVariantQualities,
  needsQualityProbe,
  parseAdtsHeader,
  parseBinaryMediaHeader,
  parseDashManifestQuality,
  parseEbmlHeader,
  parseFlacHeader,
  parseFlvHeader,
  parseH264SpsDimensions,
  parseHevcSpsDimensions,
  parseHlsManifestQuality,
  parseMp3Header,
  parseMp4Header,
  parseMpegTsHeader,
  parseOggHeader,
  parseOggLastGranule,
  parseWavHeader,
  probeMediaQuality,
} from "./media-quality.js";

function concat(...arrays) {
  let total = 0;
  for (const a of arrays) total += a.length;
  const out = new Uint8Array(total);
  let offset = 0;
  for (const a of arrays) {
    out.set(a, offset);
    offset += a.length;
  }
  return out;
}

function ascii(str) {
  const out = new Uint8Array(str.length);
  for (let i = 0; i < str.length; i += 1) {
    out[i] = str.charCodeAt(i);
  }
  return out;
}

function mp4Box(type, payload) {
  const out = new Uint8Array(8 + payload.length);
  const view = new DataView(out.buffer);
  view.setUint32(0, out.length, false);
  out.set(ascii(type), 4);
  out.set(payload, 8);
  return out;
}

function makeMp4Ftyp() {
  return mp4Box("ftyp", concat(ascii("isom"), new Uint8Array(4), ascii("isom")));
}

function makeMp4Mvhd(timescale, duration) {
  const p = new Uint8Array(20);
  const v = new DataView(p.buffer);
  v.setUint32(12, timescale, false);
  v.setUint32(16, duration, false);
  return mp4Box("mvhd", p);
}

function makeMp4TkhdV0(width, height) {
  const p = new Uint8Array(84);
  const v = new DataView(p.buffer);
  v.setUint32(76, width * 65536, false);
  v.setUint32(80, height * 65536, false);
  return mp4Box("tkhd", p);
}

function makeMp4TkhdV1(width, height) {
  const p = new Uint8Array(96);
  p[0] = 1; // version 1
  const v = new DataView(p.buffer);
  v.setUint32(88, width * 65536, false);
  v.setUint32(92, height * 65536, false);
  return mp4Box("tkhd", p);
}

function makeMp4Mdhd(timescale, duration) {
  const p = new Uint8Array(20);
  const v = new DataView(p.buffer);
  v.setUint32(12, timescale, false);
  v.setUint32(16, duration, false);
  return mp4Box("mdhd", p);
}

function makeMp4Hdlr(handlerType) {
  const p = new Uint8Array(24);
  p.set(ascii(handlerType), 8);
  return mp4Box("hdlr", p);
}

function makeMp4VideoStsd(width, height) {
  const entryPayload = new Uint8Array(78);
  const ev = new DataView(entryPayload.buffer);
  ev.setUint16(24, width, false);
  ev.setUint16(26, height, false);
  const entry = mp4Box("avc1", entryPayload);
  const head = new Uint8Array(8);
  new DataView(head.buffer).setUint32(4, 1, false);
  return mp4Box("stsd", concat(head, entry));
}

function makeMp4EsdsBox(avgBitrate, maxBitrate = avgBitrate) {
  const decConfig = new Uint8Array(15);
  decConfig[0] = 0x04;
  decConfig[1] = 13;
  const dv = new DataView(decConfig.buffer);
  dv.setUint32(2 + 5, maxBitrate, false);
  dv.setUint32(2 + 9, avgBitrate, false);

  const esBody = concat(new Uint8Array([0x00, 0x01, 0x00]), decConfig);
  const esDesc = concat(new Uint8Array([0x03, esBody.length]), esBody);
  return mp4Box("esds", concat(new Uint8Array(4), esDesc));
}

function makeMp4BtrtBox(avgBitrate, maxBitrate = avgBitrate) {
  const p = new Uint8Array(12);
  const v = new DataView(p.buffer);
  v.setUint32(4, maxBitrate, false);
  v.setUint32(8, avgBitrate, false);
  return mp4Box("btrt", p);
}

function makeMp4AudioStsd(childBox = new Uint8Array(0)) {
  const fixed = new Uint8Array(28); // version 0 AudioSampleEntry
  const entry = mp4Box("mp4a", concat(fixed, childBox));
  const head = new Uint8Array(8);
  new DataView(head.buffer).setUint32(4, 1, false);
  return mp4Box("stsd", concat(head, entry));
}

function makeMp4VideoFile({ width, height, v1 = false, useStsdOnly = false, durationSec = 10 }) {
  const tkhd = useStsdOnly
    ? makeMp4TkhdV0(0, 0)
    : v1
      ? makeMp4TkhdV1(width, height)
      : makeMp4TkhdV0(width, height);
  const stsd = makeMp4VideoStsd(width, height);
  const stbl = mp4Box("stbl", stsd);
  const minf = mp4Box("minf", stbl);
  const mdia = mp4Box("mdia", concat(makeMp4Mdhd(1000, durationSec * 1000), makeMp4Hdlr("vide"), minf));
  const trak = mp4Box("trak", concat(tkhd, mdia));
  const moov = mp4Box("moov", concat(makeMp4Mvhd(1000, durationSec * 1000), trak));
  return { ftyp: makeMp4Ftyp(), moov, file: concat(makeMp4Ftyp(), moov) };
}

function makeMp4AudioFile({ avgBitrate = 0, childType = "esds", durationSec = 100 } = {}) {
  const child =
    avgBitrate > 0
      ? childType === "btrt"
        ? makeMp4BtrtBox(avgBitrate)
        : makeMp4EsdsBox(avgBitrate)
      : new Uint8Array(0);
  const stsd = makeMp4AudioStsd(child);
  const stbl = mp4Box("stbl", stsd);
  const minf = mp4Box("minf", stbl);
  const mdia = mp4Box("mdia", concat(makeMp4Mdhd(44100, durationSec * 44100), makeMp4Hdlr("soun"), minf));
  const trak = mp4Box("trak", concat(makeMp4TkhdV0(0, 0), mdia));
  const moov = mp4Box("moov", concat(makeMp4Mvhd(1000, durationSec * 1000), trak));
  return concat(makeMp4Ftyp(), moov);
}

function ebmlElem(idBytes, data) {
  const len = data.length;
  let sizeBytes;
  if (len < 0x7f) {
    sizeBytes = new Uint8Array([0x80 | len]);
  } else {
    sizeBytes = new Uint8Array([0x40 | (len >> 8), len & 0xff]);
  }
  return concat(new Uint8Array(idBytes), sizeBytes, data);
}

function uintBytesBE(num, byteLen) {
  const out = new Uint8Array(byteLen);
  let n = num;
  for (let i = byteLen - 1; i >= 0; i -= 1) {
    out[i] = n & 0xff;
    n = Math.floor(n / 256);
  }
  return out;
}

function float64BE(num) {
  const out = new Uint8Array(8);
  new DataView(out.buffer).setFloat64(0, num, false);
  return out;
}

function makeMp3CbrFrames(bitrateKbps, count = 4) {
  // MPEG1 Layer III, 44100 Hz, non-padded, stereo
  const idxMap = { 128: 9, 192: 11, 256: 13, 320: 14 };
  const brIdx = idxMap[bitrateKbps];
  assert.ok(brIdx, `unsupported bitrate ${bitrateKbps}`);
  const frameLen = Math.floor((144 * bitrateKbps * 1000) / 44100);
  const frames = [];
  for (let i = 0; i < count; i += 1) {
    const f = new Uint8Array(frameLen);
    f[0] = 0xff;
    f[1] = 0xfb; // MPEG1, L3, no CRC
    f[2] = (brIdx << 4) | 0x00; // 44100 Hz, no padding
    f[3] = 0x00; // stereo
    frames.push(f);
  }
  return concat(...frames);
}

function makeAdtsStream(frameLen = 371, count = 5) {
  // 44100 Hz (srIdx = 4), AAC-LC
  const chunks = [];
  for (let i = 0; i < count; i += 1) {
    const f = new Uint8Array(frameLen);
    f[0] = 0xff;
    f[1] = 0xf1;
    f[2] = (1 << 6) | (4 << 2);
    f[3] = (frameLen >> 11) & 0x03;
    f[4] = (frameLen >> 3) & 0xff;
    f[5] = ((frameLen & 0x07) << 5) | 0x1f;
    f[6] = 0xfc;
    chunks.push(f);
  }
  return concat(...chunks);
}

function makeOggPage(granule, payload) {
  const header = new Uint8Array(28);
  header.set(ascii("OggS"), 0);
  header[4] = 0; // version
  const view = new DataView(header.buffer);
  const lo = granule >>> 0;
  const hi = Math.floor(granule / 0x100000000) >>> 0;
  view.setUint32(6, lo, true);
  view.setUint32(10, hi, true);
  header[26] = 1; // 1 segment
  header[27] = payload.length;
  return concat(header, payload);
}

function makeBitWriter() {
  const bits = [];
  return {
    u(val, n) {
      for (let i = n - 1; i >= 0; i -= 1) {
        bits.push((val >> i) & 1);
      }
    },
    ue(val) {
      const code = val + 1;
      const len = Math.floor(Math.log2(code)) + 1;
      for (let i = 0; i < len - 1; i += 1) bits.push(0);
      this.u(code, len);
    },
    toBytes() {
      const out = new Uint8Array(Math.ceil(bits.length / 8));
      for (let i = 0; i < bits.length; i += 1) {
        if (bits[i]) {
          out[i >> 3] |= 1 << (7 - (i & 7));
        }
      }
      return out;
    },
  };
}

function makeH264Sps({ profileIdc = 66, widthMbs, heightMapUnits, cropBottom = 0 }) {
  const bw = makeBitWriter();
  bw.u(profileIdc, 8);
  bw.u(0, 8); // constraint flags
  bw.u(40, 8); // level_idc
  bw.ue(0); // sps_id
  if (profileIdc === 100) {
    bw.ue(1); // chroma_format_idc = 4:2:0
    bw.ue(0); // bit_depth_luma_minus8
    bw.ue(0); // bit_depth_chroma_minus8
    bw.u(0, 1); // qpprime_y_zero_transform_bypass_flag
    bw.u(0, 1); // seq_scaling_matrix_present_flag
  }
  bw.ue(0); // log2_max_frame_num_minus4
  bw.ue(0); // pic_order_cnt_type
  bw.ue(0); // log2_max_pic_order_cnt_lsb_minus4
  bw.ue(2); // max_num_ref_frames
  bw.u(0, 1); // gaps_in_frame_num_value_allowed_flag
  bw.ue(widthMbs - 1);
  bw.ue(heightMapUnits - 1);
  bw.u(1, 1); // frame_mbs_only_flag
  bw.u(1, 1); // direct_8x8_inference_flag
  if (cropBottom > 0) {
    bw.u(1, 1); // frame_cropping_flag
    bw.ue(0); // left
    bw.ue(0); // right
    bw.ue(0); // top
    bw.ue(cropBottom);
  } else {
    bw.u(0, 1);
  }
  bw.u(0, 1); // vui_parameters_present_flag
  return concat(new Uint8Array([0x67]), bw.toBytes());
}

function makeTsPacket(pid, pusi, payload) {
  const pkt = new Uint8Array(188);
  pkt.fill(0xff);
  pkt[0] = 0x47;
  pkt[1] = (pusi ? 0x40 : 0x00) | ((pid >> 8) & 0x1f);
  pkt[2] = pid & 0xff;
  pkt[3] = 0x10; // payload only
  pkt.set(payload.subarray(0, 184), 4);
  return pkt;
}

function makeTsPat(pmtPid) {
  const sec = new Uint8Array(17);
  sec[0] = 0x00; // pointer
  sec[1] = 0x00; // table_id PAT
  sec[2] = 0xb0;
  sec[3] = 13; // section_length = 13 (5 header + 4 prog + 4 crc)
  sec[4] = 0x00;
  sec[5] = 0x01; // ts_id
  sec[6] = 0xc1;
  sec[7] = 0x00;
  sec[8] = 0x00;
  sec[9] = 0x00;
  sec[10] = 0x01; // program_number = 1
  sec[11] = 0xe0 | ((pmtPid >> 8) & 0x1f);
  sec[12] = pmtPid & 0xff;
  return makeTsPacket(0, true, sec);
}

function makeTsPmt(pmtPid, streams) {
  const body = [];
  for (const s of streams) {
    body.push(s.type, 0xe0 | ((s.pid >> 8) & 0x1f), s.pid & 0xff, 0xf0, 0x00);
  }
  const sectionLen = 9 + body.length + 4;
  const sec = new Uint8Array(4 + 3 + body.length + 4 + 3);
  sec[0] = 0x00; // pointer
  sec[1] = 0x02; // table_id PMT
  sec[2] = 0xb0 | ((sectionLen >> 8) & 0x0f);
  sec[3] = sectionLen & 0xff;
  sec[4] = 0x00;
  sec[5] = 0x01; // program_number
  sec[6] = 0xc1;
  sec[7] = 0x00;
  sec[8] = 0x00;
  sec[9] = 0xe1;
  sec[10] = 0x00; // PCR PID
  sec[11] = 0xf0;
  sec[12] = 0x00; // program_info_length = 0
  sec.set(new Uint8Array(body), 13);
  return makeTsPacket(pmtPid, true, sec);
}

function makePesPacket(streamId, esPayload) {
  const header = new Uint8Array([0x00, 0x00, 0x01, streamId, 0x00, 0x00, 0x80, 0x00, 0x00]);
  return concat(header, esPayload);
}

function makeByteResponse(bytes, { status = 200, headers = {}, onCancel = null, onChunk = null } = {}) {
  const h = new Map(Object.entries(headers).map(([k, v]) => [k.toLowerCase(), String(v)]));
  const chunkSize = 16384;
  let offset = 0;
  const stream = new ReadableStream({
    pull(controller) {
      if (offset >= bytes.length) {
        controller.close();
        return;
      }
      const end = Math.min(bytes.length, offset + chunkSize);
      const slice = bytes.subarray(offset, end);
      offset = end;
      if (onChunk) onChunk(slice.length);
      controller.enqueue(slice);
    },
    cancel() {
      if (onCancel) onCancel();
    },
  });
  return {
    status,
    headers: { get: (name) => h.get(String(name).toLowerCase()) ?? null },
    body: stream,
  };
}

function makeTextResponse(text, { status = 200, contentType = "text/plain" } = {}) {
  return makeByteResponse(new TextEncoder().encode(text), {
    status,
    headers: { "content-type": contentType },
  });
}

test("parseHlsManifestQuality handles master landscape, portrait, audio-only, variant follow, and media playlists", () => {
  const masterLandscape = `#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=1500000,RESOLUTION=1280x720,CODECS="avc1.4d401f,mp4a.40.2"
720p/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=4500000,RESOLUTION=1920x1080,CODECS="avc1.640028,mp4a.40.2"
1080p/index.m3u8`;
  assert.deepEqual(parseHlsManifestQuality(masterLandscape, "https://cdn.example/master.m3u8"), {
    kind: "video",
    width: 1920,
    height: 1080,
    bitrateKbps: 0,
  });

  const masterPortrait = `#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=1000000,RESOLUTION=720x1280,CODECS="avc1.4d401f,mp4a.40.2"
720.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1080x1920,CODECS="avc1.640028,mp4a.40.2"
1080.m3u8`;
  assert.deepEqual(parseHlsManifestQuality(masterPortrait, "https://cdn.example/master.m3u8"), {
    kind: "video",
    width: 1080,
    height: 1920,
    bitrateKbps: 0,
  });

  const masterAudio = `#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=64000,CODECS="mp4a.40.2"
low.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=128000,CODECS="mp4a.40.2"
high.m3u8`;
  assert.deepEqual(parseHlsManifestQuality(masterAudio, "https://cdn.example/audio.m3u8"), {
    kind: "audio",
    width: 0,
    height: 0,
    bitrateKbps: 128,
  });

  const masterNoRes = `#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=2000000
sub/stream.m3u8`;
  assert.deepEqual(parseHlsManifestQuality(masterNoRes, "https://cdn.example/live/master.m3u8"), {
    kind: "video",
    width: 0,
    height: 0,
    bitrateKbps: 0,
    followVariantUrl: "https://cdn.example/live/sub/stream.m3u8",
  });

  const mediaAudioByteRange = `#EXTM3U
#EXT-X-MAP:URI="init.mp4",BYTERANGE="720@0"
#EXTINF:10.0,
#EXT-X-BYTERANGE:160000@720
audio.m4a
#EXTINF:10.0,
#EXT-X-BYTERANGE:160000
audio.m4a`;
  const mediaRes = parseHlsManifestQuality(mediaAudioByteRange, "https://cdn.example/a/list.m3u8");
  assert.equal(mediaRes.kind, "audio");
  assert.equal(mediaRes.bitrateKbps, 128);
  assert.equal(mediaRes.initSegmentUrl, "https://cdn.example/a/init.mp4");
  assert.deepEqual(mediaRes.initByteRange, { length: 720, offset: 0, end: 719 });
  assert.equal(mediaRes.firstSegmentUrl, "https://cdn.example/a/audio.m4a");
  assert.deepEqual(mediaRes.firstSegmentByteRange, { length: 160000, offset: 720, end: 160719 });
});

test("parseDashManifestQuality supports SegmentTemplate, self-closing reps, portrait, and audio-only", () => {
  const videoMpd = `<MPD>
    <Period>
      <AdaptationSet mimeType="video/mp4">
        <SegmentTemplate media="seg_$Number$.m4s" />
        <Representation id="1" width="720" height="1280" bandwidth="1500000" />
        <Representation id="2" width="1080" height="1920" bandwidth="3200000" />
      </AdaptationSet>
      <AdaptationSet mimeType="audio/mp4">
        <Representation id="a1" bandwidth="128000" />
      </AdaptationSet>
    </Period>
  </MPD>`;
  assert.deepEqual(parseDashManifestQuality(videoMpd), {
    kind: "video",
    width: 1080,
    height: 1920,
    bitrateKbps: 0,
  });

  const audioMpd = `<MPD>
    <Period>
      <AdaptationSet contentType="audio" codecs="mp4a.40.2">
        <Representation id="a1" bandwidth="96000" />
        <Representation id="a2" bandwidth="192000" />
      </AdaptationSet>
    </Period>
  </MPD>`;
  assert.deepEqual(parseDashManifestQuality(audioMpd), {
    kind: "audio",
    width: 0,
    height: 0,
    bitrateKbps: 192,
  });
});

test("parseMp4Header parses tkhd v0/v1, stsd fallback, non-faststart moov hint, and M4A esds/btrt/duration", () => {
  const v0 = makeMp4VideoFile({ width: 1920, height: 1080 });
  assert.deepEqual(parseMp4Header(v0.file), {
    kind: "video",
    width: 1920,
    height: 1080,
    bitrateKbps: 0,
    durationSec: 10,
  });

  const v1 = makeMp4VideoFile({ width: 1080, height: 1920, v1: true });
  assert.deepEqual(parseMp4Header(v1.file), {
    kind: "video",
    width: 1080,
    height: 1920,
    bitrateKbps: 0,
    durationSec: 10,
  });

  const stsdOnly = makeMp4VideoFile({ width: 1280, height: 720, useStsdOnly: true });
  assert.deepEqual(parseMp4Header(stsdOnly.file), {
    kind: "video",
    width: 1280,
    height: 720,
    bitrateKbps: 0,
    durationSec: 10,
  });

  // Non-faststart: ftyp + big mdat header
  const mdatHeader = new Uint8Array(8);
  new DataView(mdatHeader.buffer).setUint32(0, 500_000, false);
  mdatHeader.set(ascii("mdat"), 4);
  const nonFaststart = concat(makeMp4Ftyp(), mdatHeader);
  assert.equal(parseMp4Header(nonFaststart).needRangeAt, makeMp4Ftyp().length + 500_000);

  // M4A esds
  const m4aEsds = makeMp4AudioFile({ avgBitrate: 128000, childType: "esds" });
  assert.deepEqual(parseMp4Header(m4aEsds), {
    kind: "audio",
    width: 0,
    height: 0,
    bitrateKbps: 128,
    durationSec: 100,
  });

  // M4A btrt
  const m4aBtrt = makeMp4AudioFile({ avgBitrate: 256000, childType: "btrt" });
  assert.deepEqual(parseMp4Header(m4aBtrt), {
    kind: "audio",
    width: 0,
    height: 0,
    bitrateKbps: 256,
    durationSec: 100,
  });

  // M4A duration + totalBytes fallback
  const m4aDur = makeMp4AudioFile({ avgBitrate: 0, durationSec: 100 });
  assert.deepEqual(parseMp4Header(m4aDur, 2_400_000), {
    kind: "audio",
    width: 0,
    height: 0,
    bitrateKbps: 192,
    durationSec: 100,
  });
});

test("parseEbmlHeader parses WebM/MKV video dimensions and audio bitrate from duration", () => {
  const ebmlHeader = ebmlElem([0x1a, 0x45, 0xdf, 0xa3], new Uint8Array([0x42, 0x86, 0x81, 0x01]));
  const info = ebmlElem(
    [0x15, 0x49, 0xa9, 0x66],
    concat(
      ebmlElem([0x2a, 0xd7, 0xb1], uintBytesBE(1_000_000, 3)),
      ebmlElem([0x44, 0x89], float64BE(100_000)), // 100s
    ),
  );
  const videoTrack = ebmlElem(
    [0x16, 0x54, 0xae, 0x6b],
    ebmlElem(
      [0xae],
      concat(
        ebmlElem([0x83], new Uint8Array([1])),
        ebmlElem(
          [0xe0],
          concat(
            ebmlElem([0xb0], uintBytesBE(1280, 2)),
            ebmlElem([0xba], uintBytesBE(720, 2)),
          ),
        ),
      ),
    ),
  );
  const webmVideo = concat(ebmlHeader, ebmlElem([0x18, 0x53, 0x80, 0x67], concat(info, videoTrack)));
  assert.deepEqual(parseEbmlHeader(webmVideo), {
    kind: "video",
    width: 1280,
    height: 720,
    bitrateKbps: 0,
    durationSec: 100,
  });

  const audioTrack = ebmlElem(
    [0x16, 0x54, 0xae, 0x6b],
    ebmlElem([0xae], ebmlElem([0x83], new Uint8Array([2]))),
  );
  const webmAudio = concat(ebmlHeader, ebmlElem([0x18, 0x53, 0x80, 0x67], concat(info, audioTrack)));
  assert.deepEqual(parseEbmlHeader(webmAudio, 2_000_000), {
    kind: "audio",
    width: 0,
    height: 0,
    bitrateKbps: 160,
    durationSec: 100,
  });
});

test("parseMp3Header parses CBR 320/128, Xing VBR, and large ID3v2 needRangeAt", () => {
  assert.equal(parseMp3Header(makeMp3CbrFrames(320, 4)).bitrateKbps, 320);
  assert.equal(parseMp3Header(makeMp3CbrFrames(128, 4)).bitrateKbps, 128);

  // Xing VBR: MPEG1 L3 stereo (sideInfoSize = 32), 3828 frames @ 44100 Hz = 100.0s
  // 2_400_000 bytes * 8 / 100s = 192 Kbps
  const xingFrame = makeMp3CbrFrames(128, 2);
  const xingOff = 4 + 32;
  xingFrame.set(ascii("Xing"), xingOff);
  const xv = new DataView(xingFrame.buffer);
  xv.setUint32(xingOff + 4, 0x03, false); // frames + bytes flags
  xv.setUint32(xingOff + 8, 3828, false);
  xv.setUint32(xingOff + 12, 2_400_000, false);
  const xingRes = parseMp3Header(xingFrame);
  assert.equal(xingRes.kind, "audio");
  assert.equal(xingRes.bitrateKbps, 192);

  // Large ID3v2 (> 64KB): synchsafe size 70000
  const id3 = new Uint8Array(100);
  id3.set(ascii("ID3"), 0);
  id3[3] = 3; // ID3v2.3
  const sz = 70000;
  id3[6] = (sz >> 21) & 0x7f;
  id3[7] = (sz >> 14) & 0x7f;
  id3[8] = (sz >> 7) & 0x7f;
  id3[9] = sz & 0x7f;
  assert.equal(parseMp3Header(id3).needRangeAt, 70010);
});

test("parseAdtsHeader, parseWavHeader, parseFlacHeader, parseOggHeader, parseFlvHeader", () => {
  // ADTS AAC ~128 Kbps (371 bytes per 1024 samples @ 44100 Hz -> ~127.8 Kbps -> 128)
  assert.equal(parseAdtsHeader(makeAdtsStream(371, 6)).bitrateKbps, 128);

  // WAV: byteRate = 176400 (44.1kHz * 16bit * 2ch / 8) -> 1411 Kbps
  const wav = new Uint8Array(44);
  wav.set(ascii("RIFF"), 0);
  wav.set(ascii("WAVE"), 8);
  wav.set(ascii("fmt "), 12);
  const wv = new DataView(wav.buffer);
  wv.setUint32(16, 16, true); // fmt chunk size
  wv.setUint32(28, 176400, true); // byteRate @ dataOff(20) + 8
  assert.equal(parseWavHeader(wav).bitrateKbps, 1411);

  // FLAC: 44100 Hz, 4_410_000 samples (100s), totalBytes 10_000_000 -> 800 Kbps
  const flac = new Uint8Array(42);
  flac.set(ascii("fLaC"), 0);
  flac[4] = 0x80; // last metadata block, type 0 STREAMINFO
  flac[7] = 34; // length 34
  const sr = 44100;
  flac[8 + 10] = (sr >> 12) & 0xff;
  flac[8 + 11] = (sr >> 4) & 0xff;
  flac[8 + 12] = (sr & 0x0f) << 4;
  new DataView(flac.buffer).setUint32(8 + 14, 4_410_000, false);
  const flacRes = parseFlacHeader(flac, 10_000_000);
  assert.equal(flacRes.bitrateKbps, 800);
  assert.equal(flacRes.durationSec, 100);

  // OGG Vorbis nominal bitrate = 160000
  const vorbisPayload = new Uint8Array(30);
  vorbisPayload[0] = 0x01;
  vorbisPayload.set(ascii("vorbis"), 1);
  const vv = new DataView(vorbisPayload.buffer);
  vv.setUint32(12, 48000, true);
  vv.setInt32(20, 160000, true);
  assert.equal(parseOggHeader(makeOggPage(0, vorbisPayload)).bitrateKbps, 160);

  // OGG Opus: OpusHead + tail page granule = 4_800_312 (preSkip=312 -> 100s @ 48kHz)
  const opusPayload = new Uint8Array(19);
  opusPayload.set(ascii("OpusHead"), 0);
  new DataView(opusPayload.buffer).setUint16(10, 312, true);
  const opusHeadPage = makeOggPage(0, opusPayload);
  assert.equal(parseOggHeader(opusHeadPage, 1_600_000).needTailForOgg, true);
  const tailPage = makeOggPage(4_800_312, new Uint8Array(10));
  assert.equal(parseOggLastGranule(tailPage), 4_800_312);
  const combinedOpus = concat(opusHeadPage, tailPage);
  const inlineOpus = parseOggHeader(combinedOpus, combinedOpus.length);
  assert.equal(inlineOpus.kind, "audio");
  assert.equal(inlineOpus.durationSec, 100);
  // Larger totalBytes than buffer correctly requests tail Range fetch
  assert.equal(parseOggHeader(combinedOpus, 1_600_000).needTailForOgg, true);

  // FLV AMF0 width/height
  const flvProp = (name, val) => {
    const out = new Uint8Array(2 + name.length + 1 + 8);
    out[1] = name.length;
    out.set(ascii(name), 2);
    out[2 + name.length] = 0x00;
    new DataView(out.buffer).setFloat64(3 + name.length, val, false);
    return out;
  };
  const flv = concat(ascii("FLV\x01\x05\x00\x00\x00\x09"), flvProp("width", 1280), flvProp("height", 720));
  assert.deepEqual(parseFlvHeader(flv), {
    kind: "video",
    width: 1280,
    height: 720,
    bitrateKbps: 0,
    durationSec: 0,
  });
});

test("parseH264SpsDimensions and parseMpegTsHeader parse video SPS and audio-only ADTS", () => {
  const sps720 = makeH264Sps({ profileIdc: 66, widthMbs: 80, heightMapUnits: 45 });
  assert.deepEqual(parseH264SpsDimensions(sps720), { width: 1280, height: 720 });

  const sps1080 = makeH264Sps({ profileIdc: 100, widthMbs: 120, heightMapUnits: 68, cropBottom: 4 });
  assert.deepEqual(parseH264SpsDimensions(sps1080), { width: 1920, height: 1080 });

  // MPEG-TS video stream
  const tsVideo = concat(
    makeTsPat(0x100),
    makeTsPmt(0x100, [{ type: 0x1b, pid: 0x101 }]),
    makeTsPacket(0x101, true, makePesPacket(0xe0, concat(new Uint8Array([0, 0, 0, 1]), sps1080))),
  );
  assert.deepEqual(parseMpegTsHeader(tsVideo), {
    kind: "video",
    width: 1920,
    height: 1080,
    bitrateKbps: 0,
    durationSec: 0,
  });

  // MPEG-TS audio-only ADTS stream
  const adts = makeAdtsStream(371, 4);
  const tsAudio = concat(
    makeTsPat(0x100),
    makeTsPmt(0x100, [{ type: 0x0f, pid: 0x102 }]),
    makeTsPacket(0x102, true, makePesPacket(0xc0, adts.subarray(0, 175))),
    makeTsPacket(0x102, false, adts.subarray(175, 359)),
    makeTsPacket(0x102, false, adts.subarray(359, 543)),
    makeTsPacket(0x102, false, adts.subarray(543, 727)),
    makeTsPacket(0x102, false, adts.subarray(727, 911)),
  );
  const tsAudioRes = parseMpegTsHeader(tsAudio);
  assert.equal(tsAudioRes.kind, "audio");
  assert.equal(tsAudioRes.bitrateKbps, 128);
});

test("parseBinaryMediaHeader dispatches by magic bytes and MIME fallback", () => {
  const v = makeMp4VideoFile({ width: 1280, height: 720 });
  assert.equal(parseBinaryMediaHeader(v.file).height, 720);

  const mp3 = makeMp3CbrFrames(192, 4);
  assert.equal(parseBinaryMediaHeader(mp3, { mimeType: "audio/mpeg" }).bitrateKbps, 192);
});

test("needsQualityProbe and probeMediaQuality handle manifests, 2-step probes, and Range-ignoring servers", async () => {
  assert.equal(needsQualityProbe({ media_kind: "image", url: "https://cdn/a.jpg" }), false);
  assert.equal(needsQualityProbe({ media_kind: "video", url: "https://rr1.googlevideo.com/v" }), false);
  assert.equal(needsQualityProbe({ media_kind: "video", url: "https://cdn/v.mp4", width: 1080, height: 1920, quality_source: "metadata" }), false);
  assert.equal(needsQualityProbe({ media_kind: "video", url: "https://cdn/v.mp4", width: 0, height: 720, quality_source: "hint" }), true);
  assert.equal(needsQualityProbe({ media_kind: "video", url: "https://cdn/v.mp4", width: 0, height: 0 }), true);
  assert.equal(needsQualityProbe({ media_kind: "audio", url: "https://cdn/a.mp3", bitrate_kbps: 0 }), true);
  assert.equal(needsQualityProbe({ media_kind: "audio", url: "https://cdn/a.mp3", bitrate_kbps: 128, quality_source: "probe" }), false);
  assert.equal(needsQualityProbe({ media_kind: "video", delivery: "manifest_ffmpeg", stream_type: "hls", url: "https://cdn/m.m3u8" }), true);

  // 1. HLS master probe
  const hlsRes = await probeMediaQuality(
    { url: "https://cdn.example/master.m3u8", stream_type: "hls", media_kind: "video" },
    {
      fetchImpl: async () =>
        makeTextResponse(
          '#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720\n720.m3u8\n',
          { contentType: "application/vnd.apple.mpegurl" },
        ),
    },
  );
  assert.deepEqual(hlsRes, { kind: "video", width: 1280, height: 720, bitrateKbps: 0, durationSec: 0, sizeBytes: 0 });

  // 2. DASH manifest probe
  const dashRes = await probeMediaQuality(
    { url: "https://cdn.example/manifest.mpd", stream_type: "dash", media_kind: "video" },
    {
      fetchImpl: async () =>
        makeTextResponse(
          '<MPD><AdaptationSet mimeType="video/mp4"><Representation width="1920" height="1080" bandwidth="4000000"/></AdaptationSet></MPD>',
          { contentType: "application/dash+xml" },
        ),
    },
  );
  assert.deepEqual(dashRes, { kind: "video", width: 1920, height: 1080, bitrateKbps: 0, durationSec: 0, sizeBytes: 0 });

  // 3. Non-faststart MP4: 2 Range calls
  const { ftyp, moov } = makeMp4VideoFile({ width: 1920, height: 1080 });
  const mdatSize = 200_000;
  const mdatHead = new Uint8Array(8);
  new DataView(mdatHead.buffer).setUint32(0, mdatSize, false);
  mdatHead.set(ascii("mdat"), 4);
  const totalMp4Size = ftyp.length + mdatSize + moov.length;
  const mp4Calls = [];
  const mp4Probe = await probeMediaQuality(
    { url: "https://cdn.example/nonfast.mp4", media_kind: "video", stream_type: "direct" },
    {
      fetchImpl: async (_url, opts) => {
        mp4Calls.push(opts?.headers?.Range || "");
        if (mp4Calls.length === 1) {
          return makeByteResponse(concat(ftyp, mdatHead), {
            status: 206,
            headers: {
              "content-type": "video/mp4",
              "content-range": `bytes 0-65535/${totalMp4Size}`,
            },
          });
        }
        return makeByteResponse(moov, {
          status: 206,
          headers: {
            "content-type": "video/mp4",
            "content-range": `bytes ${ftyp.length + mdatSize}-${totalMp4Size - 1}/${totalMp4Size}`,
          },
        });
      },
    },
  );
  assert.equal(mp4Calls.length, 2);
  assert.equal(mp4Calls[1], `bytes=${ftyp.length + mdatSize}-${totalMp4Size - 1}`);
  assert.equal(mp4Probe.width, 1920);
  assert.equal(mp4Probe.height, 1080);

  // 4. Large-ID3 MP3: 2 Range calls
  const id3 = new Uint8Array(100);
  id3.set(ascii("ID3"), 0);
  id3[3] = 3;
  const id3Len = 70000;
  id3[6] = (id3Len >> 21) & 0x7f;
  id3[7] = (id3Len >> 14) & 0x7f;
  id3[8] = (id3Len >> 7) & 0x7f;
  id3[9] = id3Len & 0x7f;
  const mp3Calls = [];
  const mp3Probe = await probeMediaQuality(
    { url: "https://cdn.example/bigid3.mp3", media_kind: "audio", stream_type: "direct" },
    {
      fetchImpl: async (_url, opts) => {
        mp3Calls.push(opts?.headers?.Range || "");
        if (mp3Calls.length === 1) {
          return makeByteResponse(id3, {
            status: 206,
            headers: { "content-type": "audio/mpeg", "content-range": "bytes 0-65535/5000000" },
          });
        }
        return makeByteResponse(makeMp3CbrFrames(256, 4), {
          status: 206,
          headers: { "content-type": "audio/mpeg", "content-range": "bytes 70010-86393/5000000" },
        });
      },
    },
  );
  assert.equal(mp3Calls.length, 2);
  assert.equal(mp3Calls[1], "bytes=70010-86393");
  assert.equal(mp3Probe.bitrateKbps, 256);

  // 5. OGG Opus: 2 Range calls (head + tail)
  const opusPayload = new Uint8Array(19);
  opusPayload.set(ascii("OpusHead"), 0);
  new DataView(opusPayload.buffer).setUint16(10, 312, true);
  const opusHeadPage = makeOggPage(0, opusPayload);
  const opusTailPage = makeOggPage(4_800_312, new Uint8Array(10));
  const oggCalls = [];
  const oggProbe = await probeMediaQuality(
    { url: "https://cdn.example/audio.opus", media_kind: "audio", stream_type: "direct" },
    {
      fetchImpl: async (_url, opts) => {
        oggCalls.push(opts?.headers?.Range || "");
        if (oggCalls.length === 1) {
          return makeByteResponse(opusHeadPage, {
            status: 206,
            headers: { "content-type": "audio/ogg", "content-range": "bytes 0-65535/1600000" },
          });
        }
        return makeByteResponse(opusTailPage, {
          status: 206,
          headers: { "content-type": "audio/ogg", "content-range": "bytes 1583616-1599999/1600000" },
        });
      },
    },
  );
  assert.equal(oggCalls.length, 2);
  assert.equal(oggProbe.bitrateKbps, 128);

  // 6. Server ignoring Range (200 with multi-MB stream): cancels at <= 64 KB
  const bigMp4 = concat(makeMp4VideoFile({ width: 1280, height: 720 }).file, new Uint8Array(1024 * 1024));
  let bytesPulled = 0;
  let canceled = false;
  const boundedRes = await probeMediaQuality(
    { url: "https://cdn.example/norange.mp4", media_kind: "video", stream_type: "direct" },
    {
      fetchImpl: async () =>
        makeByteResponse(bigMp4, {
          status: 200,
          headers: { "content-type": "video/mp4", "content-length": String(bigMp4.length) },
          onChunk: (n) => {
            bytesPulled += n;
          },
          onCancel: () => {
            canceled = true;
          },
        }),
    },
  );
  assert.equal(canceled, true);
  // ReadableStream default highWaterMark=1 may pre-pull one 16KB chunk ahead while canceling.
  assert.ok(bytesPulled <= 65536 + 16384, `expected <= 81920 pulled, got ${bytesPulled}`);
  assert.ok(bytesPulled < bigMp4.length / 4, "stream must cancel well before full download");
  assert.equal(boundedRes.width, 1280);
  assert.equal(boundedRes.height, 720);
});

function makeHevcSps({ width, height, chromaFormatIdc = 1, cropBottom = 0 }) {
  const bw = makeBitWriter();
  // 2-byte NAL header: forbidden=0, type=33 (SPS), layer_id=0, tid=1
  bw.u(0, 1);
  bw.u(33, 6);
  bw.u(0, 6);
  bw.u(1, 3);
  // sps body
  bw.u(0, 4); // vps_id
  bw.u(0, 3); // max_sub_layers_minus1
  bw.u(1, 1); // temporal_id_nesting_flag
  // profile_tier_level(1, 0): 96 bits
  bw.u(1, 8); // main profile
  bw.u(0, 32); // compat flags
  bw.u(0, 32); // constraint flags hi
  bw.u(0, 16); // constraint flags lo
  bw.u(120, 8); // level_idc
  bw.ue(0); // sps_id
  bw.ue(chromaFormatIdc);
  if (chromaFormatIdc === 3) bw.u(0, 1);
  bw.ue(width);
  bw.ue(height + cropBottom * 2);
  if (cropBottom > 0) {
    bw.u(1, 1); // conformance_window_flag
    bw.ue(0);
    bw.ue(0);
    bw.ue(0);
    bw.ue(cropBottom);
  } else {
    bw.u(0, 1);
  }
  return bw.toBytes();
}

test("extractHlsVariantQualities resolves relative gooqlevideo variants and VIDEO/NAME hints", () => {
  const masterUrl = "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/master.vl";
  const masterText = `#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aud",NAME="128Kbps",URI="audio_128k.vl"
#EXT-X-STREAM-INF:BANDWIDTH=1500000,RESOLUTION=1280x720,CODECS="avc1.4d401f,mp4a.40.2"
01003_720.vl
#EXT-X-STREAM-INF:BANDWIDTH=3500000,VIDEO="1080p60"
01003_1080.vl
#EXT-X-STREAM-INF:BANDWIDTH=96000,CODECS="mp4a.40.2"
audio_96.vl`;
  const variants = extractHlsVariantQualities(masterText, masterUrl);
  assert.deepEqual(variants, [
    {
      url: "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/01003_720.vl",
      kind: "video",
      width: 1280,
      height: 720,
      bitrateKbps: 0,
    },
    {
      url: "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/01003_1080.vl",
      kind: "video",
      width: 0,
      height: 1080,
      bitrateKbps: 0,
    },
    {
      url: "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/audio_96.vl",
      kind: "audio",
      width: 0,
      height: 0,
      bitrateKbps: 96,
    },
    {
      url: "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/audio_128k.vl",
      kind: "audio",
      width: 0,
      height: 0,
      bitrateKbps: 128,
    },
  ]);

  assert.equal(
    needsQualityProbe({
      media_kind: "video",
      delivery: "manifest_ffmpeg",
      stream_type: "hls",
      url: "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/01003.vl",
      width: 1280,
      height: 720,
      quality_source: "player",
    }),
    true,
  );
});

test("parseMpegTsHeader and parseBinaryMediaHeader handle fake PNG prefix and HEVC SPS", () => {
  // Fake PNG header prepended before MPEG-TS H.264 segment
  const sps1080 = makeH264Sps({ profileIdc: 100, widthMbs: 120, heightMapUnits: 68, cropBottom: 4 });
  const fakePng = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0, 0, 0, 0, 0]);
  const disguisedTs = concat(
    fakePng,
    makeTsPat(0x100),
    makeTsPmt(0x100, [{ type: 0x1b, pid: 0x101 }]),
    makeTsPacket(0x101, true, makePesPacket(0xe0, concat(new Uint8Array([0, 0, 0, 1]), sps1080))),
  );
  assert.deepEqual(parseBinaryMediaHeader(disguisedTs), {
    kind: "video",
    width: 1920,
    height: 1080,
    bitrateKbps: 0,
    durationSec: 0,
  });

  // HEVC SPS directly and inside MPEG-TS (stream_type 0x24)
  const hevcSps = makeHevcSps({ width: 1920, height: 1080, cropBottom: 4 });
  assert.deepEqual(parseHevcSpsDimensions(hevcSps), { width: 1920, height: 1080 });
  const tsHevc = concat(
    makeTsPat(0x100),
    makeTsPmt(0x100, [{ type: 0x24, pid: 0x105 }]),
    makeTsPacket(0x105, true, makePesPacket(0xe0, concat(new Uint8Array([0, 0, 0, 1]), hevcSps))),
  );
  assert.deepEqual(parseMpegTsHeader(tsHevc), {
    kind: "video",
    width: 1920,
    height: 1080,
    bitrateKbps: 0,
    durationSec: 0,
  });
});

test("probeMediaQuality handles redirects, Range 403 retry, credentials omit retry, preParsedHls, and init fallback", async () => {
  const sps720 = makeH264Sps({ profileIdc: 66, widthMbs: 80, heightMapUnits: 45 });
  const ts720 = concat(
    makeTsPat(0x100),
    makeTsPmt(0x100, [{ type: 0x1b, pid: 0x101 }]),
    makeTsPacket(0x101, true, makePesPacket(0xe0, concat(new Uint8Array([0, 0, 0, 1]), sps720))),
  );

  // 1. 302 redirect (res.url) + onVariantQualities
  let capturedVariants = [];
  const redirectProbe = await probeMediaQuality(
    { url: "https://cdn.example/start.vl", stream_type: "hls", media_kind: "video" },
    {
      onVariantQualities: (v) => {
        capturedVariants = v;
      },
      fetchImpl: async () => {
        const res = makeTextResponse(
          '#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720\n720/list.vl\n',
          { contentType: "application/mpegurl" },
        );
        res.url = "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/master.vl";
        return res;
      },
    },
  );
  assert.equal(redirectProbe.height, 720);
  assert.equal(
    capturedVariants[0].url,
    "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/720/list.vl",
  );

  // 2. Range rejected with 403 -> retries without Range and succeeds
  const rangeCalls = [];
  const retryRangeRes = await probeMediaQuality(
    { url: "https://cdn.example/no-range.mp4", media_kind: "video", stream_type: "direct" },
    {
      fetchImpl: async (_url, opts) => {
        rangeCalls.push(opts?.headers?.Range || "");
        if (opts?.headers?.Range) {
          return { status: 403, headers: { get: () => null }, body: null };
        }
        return makeByteResponse(makeMp4VideoFile({ width: 1280, height: 720 }).file, {
          status: 200,
          headers: { "content-type": "video/mp4" },
        });
      },
    },
  );
  assert.deepEqual(rangeCalls, ["bytes=0-65535", ""]);
  assert.equal(retryRangeRes.height, 720);

  // 3. credentials: "include" throws -> retries with credentials: "omit"
  const credCalls = [];
  const retryCredRes = await probeMediaQuality(
    { url: "https://cdn.example/cors-anon.mp4", media_kind: "video", stream_type: "direct" },
    {
      fetchImpl: async (_url, opts) => {
        credCalls.push(opts?.credentials);
        if (opts?.credentials === "include") {
          throw new TypeError("CORS wildcard with credentials");
        }
        return makeByteResponse(makeMp4VideoFile({ width: 1920, height: 1080 }).file, {
          status: 200,
          headers: { "content-type": "video/mp4" },
        });
      },
    },
  );
  assert.deepEqual(credCalls, ["include", "omit"]);
  assert.equal(retryCredRes.height, 1080);

  // 4. preParsedHls skips re-fetching manifest & initSegmentUrl failure falls through to firstSegmentUrl
  const preParsedCalls = [];
  const preParsedRes = await probeMediaQuality(
    {
      url: "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/01003.vl",
      stream_type: "hls",
      media_kind: "video",
    },
    {
      preParsedHls: {
        kind: "unknown",
        width: 0,
        height: 0,
        bitrateKbps: 0,
        initSegmentUrl: "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/init.mp4",
        initByteRange: null,
        firstSegmentUrl: "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/seg0.png",
        firstSegmentByteRange: null,
      },
      fetchImpl: async (url) => {
        preParsedCalls.push(url);
        if (url.endsWith("init.mp4")) {
          return { status: 404, headers: { get: () => null }, body: null };
        }
        return makeByteResponse(concat(new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0, 0, 0, 0]), ts720), {
          status: 206,
          headers: { "content-type": "image/png" },
        });
      },
    },
  );
  assert.deepEqual(preParsedCalls, [
    "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/init.mp4",
    "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/seg0.png",
  ]);
  assert.equal(preParsedRes.width, 1280);
  assert.equal(preParsedRes.height, 720);
});

test("manifest-hook.js intercepts disguised HLS fetch/XHR/arraybuffer and buffers until ready", async () => {
  const hookCode = readFileSync(new URL("./manifest-hook.js", import.meta.url), "utf8");
  const messageListeners = [];
  const posted = [];

  const mockWindow = {
    location: { origin: "https://embed.example.com", href: "https://embed.example.com/player/1" },
    addEventListener(type, fn) {
      if (type === "message") messageListeners.push(fn);
    },
    postMessage(data, origin) {
      posted.push({ data, origin });
    },
    fetch: async (url) => {
      if (String(url).includes("01003.png")) {
        return {
          ok: true,
          url: "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/final.vl",
          headers: {
            get: (k) => (k.toLowerCase() === "content-type" ? "application/mpegurl" : null),
          },
          clone() {
            return {
              text: async () => "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720\n720.vl\n",
            };
          },
        };
      }
      return {
        ok: true,
        url: String(url),
        headers: { get: () => "image/png" },
        clone() {
          return { text: async () => "not a manifest" };
        },
      };
    },
  };

  class MockXHR {
    constructor() {
      this.listeners = {};
      this.status = 200;
      this.responseType = "";
      this.responseText = "";
      this.responseURL = "";
      this.response = null;
    }
    addEventListener(type, fn) {
      this.listeners[type] = this.listeners[type] || [];
      this.listeners[type].push(fn);
    }
    open(_method, _url) {}
    send() {
      for (const fn of this.listeners.load || []) fn.call(this);
    }
  }
  mockWindow.XMLHttpRequest = MockXHR;

  vm.runInNewContext(hookCode, {
    window: mockWindow,
    URL,
    TextDecoder,
    ArrayBuffer,
    Uint8Array,
    WeakMap,
    WeakSet,
  });

  // 1. Disguised fetch with application/mpegurl + redirect res.url
  await mockWindow.fetch("https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/01003.png");
  await new Promise((resolve) => setImmediate(resolve));

  // 2. XHR text on .vl
  const xhrText = new MockXHR();
  xhrText.open("GET", "/manifest-s1/01003.vl");
  xhrText.responseURL = "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/01003.vl";
  xhrText.responseText = "#EXTM3U\n#EXTINF:4.0,\nseg0.ts\n";
  xhrText.send();

  // 3. XHR arraybuffer with #EXTM3U
  const xhrArr = new MockXHR();
  xhrArr.responseType = "arraybuffer";
  xhrArr.open("GET", "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/ab.vl");
  xhrArr.response = new TextEncoder().encode("  #EXTM3U\n#EXTINF:4.0,\nseg1.ts\n").buffer;
  xhrArr.send();

  // 4. XHR arraybuffer with binary garbage -> ignored
  const xhrBin = new MockXHR();
  xhrBin.responseType = "arraybuffer";
  xhrBin.open("GET", "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/seg0.ts");
  xhrBin.response = new Uint8Array([0x47, 0x40, 0x00, 0x10, 0xff, 0xff, 0xff, 0xff, 0xff]).buffer;
  xhrBin.send();

  // Buffered before ready
  assert.equal(posted.length, 0);

  // Ready flushes all 3 in order
  for (const fn of messageListeners) {
    fn({ source: mockWindow, data: { source: "smf-manifest-ready" } });
  }
  assert.equal(posted.length, 3);
  assert.equal(posted[0].origin, "https://embed.example.com");
  assert.equal(posted[0].data.source, "smf-manifest-hook");
  assert.equal(
    posted[0].data.responseUrl,
    "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/final.vl",
  );
  assert.equal(
    posted[1].data.responseUrl,
    "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/01003.vl",
  );
  assert.ok(posted[2].data.text.includes("seg1.ts"));
});
