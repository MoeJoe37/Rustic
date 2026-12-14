//! M11 Web Audio (`media.webaudio`), WebCodecs & Media Capabilities
//! (`media.webcodecs`), MediaSource (MSE), and Clear Key EME integration tests.

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

use rustic_bindings::dom_exception;
use rustic_bindings::page::{self, PageTree};
use rustic_dom::{Document, DocumentLimits};
use rustic_js::runtime::Agent;

#[derive(Debug)]
struct Tree(RefCell<Document>);

impl PageTree for Tree {
    fn read(&self) -> Option<Ref<'_, Document>> {
        self.0.try_borrow().ok()
    }

    fn write(&self) -> Option<RefMut<'_, Document>> {
        self.0.try_borrow_mut().ok()
    }
}

fn setup() -> Agent {
    let doc = Document::new(DocumentLimits::default()).unwrap();
    let mut agent = Agent::new().unwrap();
    dom_exception::install(&mut agent).unwrap();
    page::install(&mut agent, Rc::new(Tree(RefCell::new(doc)))).unwrap();
    agent
}

fn run_async(agent: &mut Agent, body: &str) -> String {
    let wrapped = format!(
        "var __status = 'pending';
         function eq(a, b) {{
             if (a !== b) throw new Error('expected ' + String(b) + ', got ' + String(a));
         }}
         function ok(cond, msg) {{
             if (!cond) throw new Error(msg || 'assertion failed');
         }}
         (async () => {{
             {body}
         }})().then(
             () => {{ __status = 'pass'; }},
             (e) => {{ __status = (e && e.name ? e.name + ': ' : '') + String(e && e.message ? e.message : e); }}
         );
         __status"
    );
    let _ = agent.evaluate(&wrapped).unwrap();
    agent.run_jobs().unwrap();
    let val = agent.evaluate("__status").unwrap();
    let s = val.as_string().unwrap();
    agent.heap.string(s).to_text()
}

#[test]
fn webaudio_audio_context_lifecycle_and_factories() {
    let mut agent = setup();
    let res = run_async(
        &mut agent,
        r#"
        const ctx = new AudioContext({ sampleRate: 44100 });
        eq(ctx instanceof AudioContext, true);
        eq(ctx instanceof BaseAudioContext, true);
        eq(ctx.sampleRate, 44100);
        eq(ctx.currentTime, 0);
        eq(ctx.state, 'running');
        ok(ctx.destination instanceof AudioDestinationNode);
        ok(ctx.audioWorklet instanceof AudioWorklet);

        await ctx.suspend();
        eq(ctx.state, 'suspended');
        await ctx.resume();
        eq(ctx.state, 'running');

        const buf = ctx.createBuffer(2, 256, 44100);
        eq(buf.numberOfChannels, 2);
        eq(buf.length, 256);
        eq(buf.sampleRate, 44100);
        const ch0 = buf.getChannelData(0);
        eq(ch0 instanceof Float32Array, true);
        eq(ch0.length, 256);
        eq(buf.getChannelData(0), ch0);

        const gain = ctx.createGain();
        const osc = ctx.createOscillator();
        const filt = ctx.createBiquadFilter();
        const an = ctx.createAnalyser();
        const src = ctx.createBufferSource();
        eq(gain.context, ctx);
        eq(osc.type, 'sine');
        eq(filt.type, 'lowpass');
        eq(an.fftSize, 2048);
        eq(an.frequencyBinCount, 1024);
        eq(src.loop, false);

        await ctx.close();
        eq(ctx.state, 'closed');

        let failed = '';
        try {
            await ctx.resume();
        } catch (e) {
            failed = e.name;
        }
        eq(failed, 'InvalidStateError');
        "#,
    );
    assert_eq!(res, "pass");
}

#[test]
fn webaudio_offline_dsp_oscillator_gain_biquad_analyser() {
    let mut agent = setup();
    let res = run_async(
        &mut agent,
        r#"
        const sr = 48000;
        const frames = 2048;
        const offline = new OfflineAudioContext(2, frames, sr);
        eq(offline instanceof OfflineAudioContext, true);
        eq(offline instanceof BaseAudioContext, true);
        eq(offline.length, frames);
        eq(offline.sampleRate, sr);

        const osc = offline.createOscillator();
        osc.type = 'sine';
        osc.frequency.value = 440;

        const gain = offline.createGain();
        gain.gain.value = 0.5;

        const filter = offline.createBiquadFilter();
        filter.type = 'lowpass';
        filter.frequency.value = 1200;
        filter.Q.value = 0.707;

        const analyser = offline.createAnalyser();
        analyser.fftSize = 256;

        osc.connect(gain).connect(filter).connect(analyser).connect(offline.destination);
        osc.start(0);

        const rendered = await offline.startRendering();
        eq(rendered instanceof AudioBuffer, true);
        eq(rendered.numberOfChannels, 2);
        eq(rendered.length, frames);
        eq(offline.state, 'closed');

        const left = rendered.getChannelData(0);
        const right = rendered.getChannelData(1);
        eq(left instanceof Float32Array, true);
        eq(left.length, frames);

        let sumSq = 0;
        let peak = 0;
        let nonZero = 0;
        for (let i = 0; i < frames; i++) {
            const s = left[i];
            ok(Number.isFinite(s), 'sample must be finite');
            ok(Math.abs(s - right[i]) < 1e-6, 'stereo channels must match');
            const abs = Math.abs(s);
            if (abs > peak) peak = abs;
            if (abs > 1e-4) nonZero++;
            sumSq += s * s;
        }
        const rms = Math.sqrt(sumSq / frames);
        ok(nonZero > 1800, 'expected mostly non-zero synthesized samples, got ' + nonZero);
        ok(rms > 0.15 && rms < 0.45, 'expected attenuated sine RMS in (0.15, 0.45), got ' + rms);
        ok(peak > 0.25 && peak <= 0.65, 'expected bounded peak <= 0.65, got ' + peak);

        // AnalyserNode should have captured real time-domain samples.
        const tdFloat = new Float32Array(256);
        analyser.getFloatTimeDomainData(tdFloat);
        let tdPeak = 0;
        for (let i = 0; i < 256; i++) {
            if (Math.abs(tdFloat[i]) > tdPeak) tdPeak = Math.abs(tdFloat[i]);
        }
        ok(tdPeak > 0.1, 'analyser float time-domain data should be non-zero');

        const tdByte = new Uint8Array(256);
        analyser.getByteTimeDomainData(tdByte);
        let spread = 0;
        for (let i = 0; i < 256; i++) {
            const d = Math.abs(tdByte[i] - 128);
            if (d > spread) spread = d;
        }
        ok(spread > 15, 'analyser byte time-domain data should deviate from 128');

        // Calling startRendering() a second time rejects with InvalidStateError.
        let secondErr = '';
        try {
            await offline.startRendering();
        } catch (e) {
            secondErr = e.name;
        }
        eq(secondErr, 'InvalidStateError');
        "#,
    );
    assert_eq!(res, "pass");
}

#[test]
fn webaudio_param_automation_buffer_source_and_cycle_safety() {
    let mut agent = setup();
    let res = run_async(
        &mut agent,
        r#"
        // 1. Gain automation ramp from 0.1 -> 0.9 over 1024 frames.
        const sr = 10240;
        const offline = new OfflineAudioContext(1, 1024, sr);
        const buf = offline.createBuffer(1, 16, sr);
        const srcData = buf.getChannelData(0);
        for (let i = 0; i < 16; i++) srcData[i] = 1.0;

        const src = offline.createBufferSource();
        src.buffer = buf;
        src.loop = true;

        const gain = offline.createGain();
        gain.gain.setValueAtTime(0.1, 0.0);
        gain.gain.linearRampToValueAtTime(0.9, 0.1);

        src.connect(gain).connect(offline.destination);
        src.start(0);

        const out = await offline.startRendering();
        const ch = out.getChannelData(0);
        ok(ch[0] > 0.08 && ch[0] < 0.15, 'ramp start near 0.1, got ' + ch[0]);
        ok(ch[512] > 0.45 && ch[512] < 0.55, 'ramp mid near 0.5, got ' + ch[512]);
        ok(ch[1000] > 0.85 && ch[1000] < 0.95, 'ramp end near 0.9, got ' + ch[1000]);

        // 2. Feedback cycle in graph must terminate deterministically without hanging.
        const cyc = new OfflineAudioContext(1, 256, 48000);
        const osc = cyc.createOscillator();
        const g1 = cyc.createGain();
        const g2 = cyc.createGain();
        g1.gain.value = 0.5;
        g2.gain.value = 0.5;
        osc.connect(g1);
        g1.connect(g2);
        g2.connect(g1); // cycle!
        g2.connect(cyc.destination);
        osc.start(0);
        const cycBuf = await cyc.startRendering();
        eq(cycBuf.length, 256);
        "#,
    );
    assert_eq!(res, "pass");
}

#[test]
fn webaudio_worklet_custom_processor_rendering() {
    let mut agent = setup();
    let res = run_async(
        &mut agent,
        r#"
        const offline = new OfflineAudioContext(1, 256, 48000);
        const code = `
            class ScaleOffsetProcessor extends AudioWorkletProcessor {
                process(inputs, outputs, parameters) {
                    const inp = inputs[0][0];
                    const out = outputs[0][0];
                    for (let i = 0; i < out.length; i++) {
                        out[i] = inp[i] * 0.5 + 0.25;
                    }
                    return true;
                }
            }
            registerProcessor('scale-offset', ScaleOffsetProcessor);
        `;
        const url = 'data:application/javascript,' + encodeURIComponent(code);
        await offline.audioWorklet.addModule(url);

        // Constant 0.5 input via AudioBufferSourceNode -> AudioWorkletNode -> destination.
        // Expected output: 0.5 * 0.5 + 0.25 = 0.5.
        const inBuf = offline.createBuffer(1, 256, 48000);
        inBuf.getChannelData(0).fill(0.5);
        const src = offline.createBufferSource();
        src.buffer = inBuf;
        const workletNode = new AudioWorkletNode(offline, 'scale-offset');
        src.connect(workletNode).connect(offline.destination);
        src.start(0);

        const rendered = await offline.startRendering();
        const samples = rendered.getChannelData(0);
        eq(samples.length, 256);
        for (let i = 0; i < 256; i++) {
            ok(Math.abs(samples[i] - 0.5) < 1e-5, 'expected 0.5 at ' + i + ', got ' + samples[i]);
        }

        // Unregistered processor throws InvalidStateError.
        let errName = '';
        try {
            new AudioWorkletNode(offline, 'does-not-exist');
        } catch (e) {
            errName = e.name;
        }
        eq(errName, 'InvalidStateError');
        "#,
    );
    assert_eq!(res, "pass");
}

#[test]
fn webaudio_limits_and_negative_validation() {
    let mut agent = setup();
    let res = run_async(
        &mut agent,
        r#"
        function expectErr(fn, expectedName) {
            let got = '';
            try {
                fn();
            } catch (e) {
                got = e.name;
            }
            eq(got, expectedName);
        }

        // Invalid channels (> 32 or 0)
        expectErr(() => new OfflineAudioContext(33, 128, 48000), 'NotSupportedError');
        expectErr(() => new OfflineAudioContext(0, 128, 48000), 'NotSupportedError');
        // Invalid sample rate
        expectErr(() => new OfflineAudioContext(1, 128, 100), 'NotSupportedError');
        expectErr(() => new OfflineAudioContext(1, 128, 999999), 'NotSupportedError');
        // Excessive render frames
        expectErr(() => new OfflineAudioContext(1, 50000000, 48000), 'NotSupportedError');

        // Cross-context connect fails with InvalidAccessError
        const c1 = new AudioContext();
        const c2 = new AudioContext();
        expectErr(() => c1.createGain().connect(c2.destination), 'InvalidAccessError');

        // Analyser invalid fftSize
        const an = c1.createAnalyser();
        expectErr(() => { an.fftSize = 100; }, 'IndexSizeError');

        // Oscillator double start / stop before start
        const o1 = c1.createOscillator();
        expectErr(() => o1.stop(0), 'InvalidStateError');
        o1.start(0);
        expectErr(() => o1.start(0), 'InvalidStateError');

        // Exponential ramp to 0 throws RangeError
        const g = c1.createGain();
        expectErr(() => g.gain.exponentialRampToValueAtTime(0, 1.0), 'RangeError');

        // Node budget limit (512 nodes max per context)
        const limCtx = new AudioContext();
        let hitLimit = '';
        try {
            for (let i = 0; i < 600; i++) {
                limCtx.createGain();
            }
        } catch (e) {
            hitLimit = e.name;
        }
        eq(hitLimit, 'QuotaExceededError');
        "#,
    );
    assert_eq!(res, "pass");
}

#[test]
fn webcodecs_frames_audio_data_codecs_and_media_capabilities() {
    let mut agent = setup();
    let res = run_async(
        &mut agent,
        r#"
        // 1. VideoFrame lifecycle + copyTo + clone + close -> InvalidStateError.
        const rgba = new Uint8Array(4 * 4 * 4);
        for (let i = 0; i < rgba.length; i++) rgba[i] = i & 0xff;
        const vf = new VideoFrame(rgba, {
            format: 'RGBA',
            codedWidth: 4,
            codedHeight: 4,
            timestamp: 1000,
            duration: 33333,
        });
        eq(vf.codedWidth, 4);
        eq(vf.codedHeight, 4);
        eq(vf.format, 'RGBA');
        eq(vf.timestamp, 1000);
        eq(vf.duration, 33333);
        eq(vf.allocationSize(), 64);

        const copyBuf = new Uint8Array(64);
        await vf.copyTo(copyBuf);
        eq(copyBuf[0], 0);
        eq(copyBuf[63], 63);

        const cloned = vf.clone();
        eq(cloned.codedWidth, 4);
        eq(cloned.allocationSize(), 64);

        vf.close();
        eq(vf.format, null);
        let closedErr = '';
        try { vf.allocationSize(); } catch (e) { closedErr = e.name; }
        eq(closedErr, 'InvalidStateError');

        let cloneErr = '';
        try { vf.clone(); } catch (e) { cloneErr = e.name; }
        eq(cloneErr, 'InvalidStateError');

        let copyErr = '';
        try { await vf.copyTo(copyBuf); } catch (e) { copyErr = e.name; }
        eq(copyErr, 'InvalidStateError');

        // 2. AudioData lifecycle + copyTo + close -> InvalidStateError.
        const pcm = new Float32Array([0.25, -0.25, 0.5, -0.5]);
        const ad = new AudioData({
            format: 'f32',
            sampleRate: 48000,
            numberOfFrames: 2,
            numberOfChannels: 2,
            timestamp: 500,
            data: pcm,
        });
        eq(ad.format, 'f32');
        eq(ad.sampleRate, 48000);
        eq(ad.numberOfFrames, 2);
        eq(ad.numberOfChannels, 2);
        eq(ad.allocationSize({ planeIndex: 0 }), 16);

        const pcmOut = new Float32Array(4);
        ad.copyTo(pcmOut, { planeIndex: 0 });
        eq(pcmOut[0], 0.25);
        eq(pcmOut[3], -0.5);

        ad.close();
        eq(ad.format, null);
        let adClosedErr = '';
        try { ad.copyTo(pcmOut, { planeIndex: 0 }); } catch (e) { adClosedErr = e.name; }
        eq(adClosedErr, 'InvalidStateError');

        // 3. VideoDecoder + AudioDecoder + isConfigSupported.
        const vp9Support = await VideoDecoder.isConfigSupported({ codec: 'vp09.00.10.08' });
        eq(vp9Support.supported, true);
        const av1Support = await VideoDecoder.isConfigSupported({ codec: 'av01.0.04M.08' });
        eq(av1Support.supported, true);
        const h264Support = await VideoDecoder.isConfigSupported({ codec: 'avc1.42E01E' });
        eq(h264Support.supported, true);
        const hevcSupport = await VideoDecoder.isConfigSupported({ codec: 'hev1.1.6.L93.B0' });
        eq(hevcSupport.supported, false);

        const opusSupport = await AudioDecoder.isConfigSupported({ codec: 'opus' });
        eq(opusSupport.supported, true);
        const aacSupport = await AudioDecoder.isConfigSupported({ codec: 'mp4a.40.2' });
        eq(aacSupport.supported, true);
        const ac3Support = await AudioDecoder.isConfigSupported({ codec: 'ac-3' });
        eq(ac3Support.supported, false);

        const decodedFrames = [];
        const vdec = new VideoDecoder({
            output: (frame) => decodedFrames.push(frame),
            error: (e) => { throw e; },
        });
        eq(vdec.state, 'unconfigured');
        vdec.configure({ codec: 'vp8', codedWidth: 4, codedHeight: 4 });
        eq(vdec.state, 'configured');

        // First chunk must be 'key' -> 'delta' throws DataError.
        const badDelta = new EncodedVideoChunk({
            type: 'delta',
            timestamp: 0,
            data: new Uint8Array([1, 2, 3, 4]),
        });
        let deltaErr = '';
        try { vdec.decode(badDelta); } catch (e) { deltaErr = e.name; }
        eq(deltaErr, 'DataError');

        const keyChunk = new EncodedVideoChunk({
            type: 'key',
            timestamp: 42,
            duration: 16666,
            data: new Uint8Array([9, 8, 7, 6]),
        });
        eq(keyChunk.byteLength, 4);
        vdec.decode(keyChunk);
        await vdec.flush();
        eq(decodedFrames.length, 1);
        eq(decodedFrames[0].timestamp, 42);
        decodedFrames[0].close();

        vdec.reset();
        eq(vdec.state, 'unconfigured');
        vdec.close();
        eq(vdec.state, 'closed');

        const decodedAudio = [];
        const adec = new AudioDecoder({
            output: (d) => decodedAudio.push(d),
            error: (e) => { throw e; },
        });
        adec.configure({ codec: 'flac', sampleRate: 48000, numberOfChannels: 2 });
        adec.decode(new EncodedAudioChunk({
            type: 'key',
            timestamp: 100,
            data: new Uint8Array(16),
        }));
        await adec.flush();
        eq(decodedAudio.length, 1);
        eq(decodedAudio[0].sampleRate, 48000);
        decodedAudio[0].close();
        adec.close();
        cloned.close();

        // 4. navigator.mediaCapabilities.decodingInfo & encodingInfo.
        const openDec = await navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            video: { contentType: 'video/webm; codecs="vp09.00.10.08"' },
            audio: { contentType: 'audio/webm; codecs="opus"' },
        });
        eq(openDec.supported, true);
        eq(openDec.smooth, true);

        const propDec = await navigator.mediaCapabilities.decodingInfo({
            type: 'media-source',
            video: { contentType: 'video/mp4; codecs="hev1.1.6.L93.B0"' },
        });
        eq(propDec.supported, false);
        eq(propDec.smooth, false);
        eq(propDec.powerEfficient, false);

        const openEnc = await navigator.mediaCapabilities.encodingInfo({
            type: 'record',
            audio: { contentType: 'audio/flac' },
        });
        eq(openEnc.supported, true);
        eq(openEnc.powerEfficient, true);
        "#,
    );
    assert_eq!(res, "pass");
}

#[test]
fn mse_and_clearkey_eme_surfaces() {
    let mut agent = setup();
    let res = run_async(
        &mut agent,
        r#"
        // 1. MediaSource.isTypeSupported
        eq(MediaSource.isTypeSupported('video/webm; codecs="vp09.00.10.08, opus"'), true);
        eq(MediaSource.isTypeSupported('video/mp4; codecs="av01.0.04M.08"'), true);
        eq(MediaSource.isTypeSupported('audio/webm; codecs="opus"'), true);
        eq(MediaSource.isTypeSupported('video/mp4; codecs="avc1.42E01E"'), true);
        eq(MediaSource.isTypeSupported('video/mp4; codecs="hev1.1.6.L93.B0"'), false);
        eq(MediaSource.isTypeSupported('video/x-unknown'), false);

        // 2. MediaSource + SourceBuffer + TimeRanges + quota/unsupported rejection.
        const ms = new MediaSource();
        eq(ms.readyState, 'open');
        eq(ms.sourceBuffers.length, 0);

        let unsupErr = '';
        try {
            ms.addSourceBuffer('video/x-unknown');
        } catch (e) {
            unsupErr = e.name;
        }
        eq(unsupErr, 'NotSupportedError');

        const sb = ms.addSourceBuffer('video/webm; codecs="vp8"');
        eq(ms.sourceBuffers.length, 1);
        eq(sb.buffered.length, 0);

        sb.appendBuffer(new Uint8Array(65536));
        eq(sb.buffered.length, 1);
        eq(sb.buffered.start(0), 0);
        ok(sb.buffered.end(0) >= 0.99, 'expected >= 1s buffered');

        // TimeRanges out-of-bounds throws IndexSizeError.
        let trErr = '';
        try { sb.buffered.start(5); } catch (e) { trErr = e.name; }
        eq(trErr, 'IndexSizeError');

        // Quota exceeded (> 16 MiB) throws QuotaExceededError and preserves prior state.
        const beforeEnd = sb.buffered.end(0);
        let quotaErr = '';
        try {
            sb.appendBuffer(new Uint8Array(17 * 1024 * 1024));
        } catch (e) {
            quotaErr = e.name;
        }
        eq(quotaErr, 'QuotaExceededError');
        eq(sb.buffered.end(0), beforeEnd);

        sb.remove(0, 0.5);
        eq(sb.buffered.length, 1);
        ok(Math.abs(sb.buffered.start(0) - 0.5) < 1e-6);

        sb.abort();
        ms.endOfStream();
        eq(ms.readyState, 'ended');

        // 3. Clear Key EME supported; proprietary CDMs rejected with NotSupportedError.
        let widevineErr = '';
        try {
            await navigator.requestMediaKeySystemAccess('com.widevine.alpha', [
                { initDataTypes: ['cenc'] },
            ]);
        } catch (e) {
            widevineErr = e.name;
        }
        eq(widevineErr, 'NotSupportedError');

        let fairplayErr = '';
        try {
            await navigator.requestMediaKeySystemAccess('com.apple.fps', [
                { initDataTypes: ['sinf'] },
            ]);
        } catch (e) {
            fairplayErr = e.name;
        }
        eq(fairplayErr, 'NotSupportedError');

        const access = await navigator.requestMediaKeySystemAccess('org.w3.clearkey', [
            { initDataTypes: ['cenc'] },
        ]);
        eq(access.keySystem, 'org.w3.clearkey');
        ok(Array.isArray(access.getConfiguration().initDataTypes));

        const keys = await access.createMediaKeys();
        const session = keys.createSession('temporary');
        eq(session.sessionId, '');

        await session.generateRequest('cenc', new Uint8Array([1, 2, 3, 4]));
        ok(session.sessionId.startsWith('clearkey-session-'));

        const jwk = '{"keys":[{"kty":"oct","kid":"key-id-1","k":"aaaaaaaaaaaaaaaaaaaaaa"}]}';
        const jwkBytes = new TextEncoder().encode(jwk);
        await session.update(jwkBytes);
        eq(session.keyStatuses.size, 1);
        eq(session.keyStatuses.has('key-id-1'), true);
        eq(session.keyStatuses.get('key-id-1'), 'usable');

        await session.close();
        eq(session.keyStatuses.size, 0);
        await session.closed;
        "#,
    );
    assert_eq!(res, "pass");
}
