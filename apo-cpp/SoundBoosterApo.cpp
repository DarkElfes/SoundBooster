// Sound Booster APO — a system audio effect (Endpoint Effect) that Windows
// loads into audiodg.exe and routes all of the device's audio through.
//
// Written in C++/ATL because the audio engine creates APOs via COM aggregation,
// and ATL implements it correctly (CComCoClass => DECLARE_AGGREGATABLE).
//
// Parameters (level, mode) come from the shared memory Global\SoundBooster.Params.v1,
// created by the SoundBoosterSvc service (Rust). The Params layout must
// match core/src/dsp.rs.

#define WIN32_LEAN_AND_MEAN
#define _ATL_FREE_THREADED
#define _ATL_NO_AUTOMATIC_NAMESPACE
#include <windows.h>
#include <atlbase.h>
#include <atlcom.h>
#include <sddl.h>
#include <mmreg.h>
#include <ks.h>
#include <ksmedia.h>
#include <audioenginebaseapo.h>
#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstdarg>
#include <ctime>
#include <new>
#include <cstdio>
#include <cstdint>
#include <cstring>
#include <mutex>
#include <vector>

using namespace ATL;

// {59FC823C-CC25-43BE-973D-FA49DA34548A}
static const CLSID CLSID_SoundBoosterApo = {0x59fc823c, 0xcc25, 0x43be, {0x97, 0x3d, 0xfa, 0x49, 0xda, 0x34, 0x54, 0x8a}};
class DECLSPEC_UUID("59FC823C-CC25-43BE-973D-FA49DA34548A") SoundBoosterApoClass;

// ------------------------------------------------------------------ shared parameters

namespace diag {
enum : int {
    GET_CLASS_OBJECT = 0, CREATE_INSTANCE, INITIALIZE, IN_FORMAT_CALLS, IN_FORMAT_REJECTS,
    OUT_FORMAT_CALLS, OUT_FORMAT_REJECTS, LOCK_CALLS, LOCK_FAILS, REG_PROPS,
    LAST_REJECT_TAG, LAST_REJECT_CH_RATE, HOST_PID, UNLOCK_CALLS, LAST_LOCK,
};
}

struct Params {
    std::atomic<uint32_t> boost_percent;  // 0 => 100
    std::atomic<uint32_t> disabled;       // 0 => enabled
    std::atomic<uint32_t> mode;           // 0 limiter, 1 superboost, 2 raw
    std::atomic<float> meter_peak;
    std::atomic<float> meter_gr_db;
    std::atomic<uint32_t> flags;          // FLAG_* bits

    std::atomic<uint64_t> heartbeat;
    std::atomic<uint32_t> instances;
    std::atomic<uint32_t> diag[15];
};
static_assert(sizeof(Params) == 96, "Params layout must match core/src/dsp.rs");
static_assert(offsetof(Params, flags) == 20, "layout");
static_assert(offsetof(Params, heartbeat) == 24, "layout");
static constexpr uint32_t FLAG_SMALL_SPEAKERS = 1;
static_assert(offsetof(Params, instances) == 32, "layout");
static_assert(offsetof(Params, diag) == 36, "layout");

static bool InAudiodg() {
    static const bool v = [] {
        wchar_t path[MAX_PATH] = {};
        GetModuleFileNameW(nullptr, path, MAX_PATH);
        const wchar_t* name = wcsrchr(path, L'\\');
        return _wcsicmp(name ? name + 1 : path, L"audiodg.exe") == 0;
    }();
    return v;
}

static void Log(const char* fmt, ...) {
    static std::atomic<int> lines{0};
    if (!InAudiodg() || lines.fetch_add(1) >= 500) return;
    char msg[1024];
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(msg, sizeof msg, fmt, ap);
    va_end(ap);
    FILE* f = nullptr;
    if (_wfopen_s(&f, L"C:\\ProgramData\\SoundBooster\\apo.log", L"a") == 0 && f) {
        fprintf(f, "%llu pid=%lu %s\n", (unsigned long long)time(nullptr), GetCurrentProcessId(), msg);
        fclose(f);
    }
}

static Params* OpenShared() {
    const wchar_t* name = L"Global\\SoundBooster.Params.v1";
    PSECURITY_DESCRIPTOR sd = nullptr;
    SECURITY_ATTRIBUTES sa{sizeof sa, nullptr, FALSE};
    if (ConvertStringSecurityDescriptorToSecurityDescriptorW(
            L"D:(A;;GA;;;WD)(A;;GA;;;SY)(A;;GA;;;LS)(A;;GA;;;BA)S:(ML;;NW;;;LW)", SDDL_REVISION_1, &sd, nullptr))
        sa.lpSecurityDescriptor = sd;
    HANDLE h = CreateFileMappingW(INVALID_HANDLE_VALUE, sd ? &sa : nullptr, PAGE_READWRITE, 0, sizeof(Params), name);
    DWORD createErr = h ? 0 : GetLastError();
    if (sd) LocalFree(sd);
    if (!h) h = OpenFileMappingW(FILE_MAP_ALL_ACCESS, FALSE, name);
    if (!h) {
        Log("shared memory UNAVAILABLE create=%lu open=%lu -> local defaults", createErr, GetLastError());
        return nullptr;
    }
    void* view = MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, sizeof(Params));
    if (!view) {
        Log("MapViewOfFile failed %lu", GetLastError());
        CloseHandle(h);
        return nullptr;
    }
    // keep the handle and view until the process exits (DllCanUnloadNow => S_FALSE)
    Log("shared memory OK");
    return static_cast<Params*>(view);
}

static Params& P() {
    static Params* p = [] {
        Params* s = InAudiodg() ? OpenShared() : nullptr;
        if (!s) {
            static Params local{};
            s = &local;
            // for tests: SOUNDBOOSTER_TEST_PERCENT=500
            wchar_t buf[16];
            if (GetEnvironmentVariableW(L"SOUNDBOOSTER_TEST_PERCENT", buf, 16)) s->boost_percent = _wtoi(buf);        }
        s->diag[diag::HOST_PID] = GetCurrentProcessId();
        return s;
    }();
    return *p;
}

static void Count(int i) { P().diag[i].fetch_add(1, std::memory_order_relaxed); }

// ------------------------------------------------------------------ DSP (port of core/src/dsp.rs)
// Constants and order of operations must match the Rust version: it is covered by the loudness tests.

namespace dsp {
constexpr float CEILING = 0.97f;
constexpr float HOLD_MS = 10.0f;
constexpr float RELEASE_MS = 80.0f;
constexpr float UP_TARGET_DB = -16.0f;
constexpr float UP_AMOUNT = 0.5f;
constexpr float UP_MAX_DB = 12.0f;
constexpr float UP_GATE_DB = -60.0f;
constexpr float CLIP_HEADROOM_DB = 4.0f;
constexpr float CLIP_KNEE = 0.85f;
constexpr float HPF_HZ = 120.0f;

inline float Coef(float sr, float ms) { return std::exp(-1.0f / (sr * ms / 1000.0f)); }

// linear up to CLIP_KNEE*ceiling, then a tanh knee towards the ceiling (continuous derivative)
inline float SoftClip(float x) {
    float u = std::fabs(x) / CEILING;
    if (u <= CLIP_KNEE) return x;
    const float r = 1.0f - CLIP_KNEE;
    float y = CLIP_KNEE + r * std::tanh((u - CLIP_KNEE) / r);
    return std::copysign(y * CEILING, x);
}

inline float UpwardDb(float levelDb) {
    if (levelDb < UP_GATE_DB) return 0.0f;
    float v = (UP_TARGET_DB - levelDb) * UP_AMOUNT;
    return v < 0.0f ? 0.0f : (v > UP_MAX_DB ? UP_MAX_DB : v);
}
}  // namespace dsp

class BoostProcessor {
public:
    static constexpr uint32_t LOOKAHEAD_MS = 5;

    BoostProcessor(uint32_t rate, uint32_t channels) {
        using namespace dsp;
        const uint32_t r = rate < 8000 ? 8000 : rate;
        const float sr = (float)r;
        ch_ = channels ? channels : 1;
        look_ = (size_t)(r * LOOKAHEAD_MS / 1000);
        if (look_ < 1) look_ = 1;
        window_ = look_ + (size_t)(sr * HOLD_MS / 1000.0f);
        delay_.assign(look_ * ch_, 0.0f);
        dqVal_.assign(window_ + 2, 0.0f);
        dqIdx_.assign(window_ + 2, 0);
        hpState_.assign(ch_ * 4, 0.0f);
        // 2nd-order Butterworth high-pass (RBJ cookbook, Q = 1/sqrt2)
        const float w0 = 2.0f * 3.14159265358979f * HPF_HZ / sr;
        const float alpha = std::sin(w0) * 0.70710678118654752f;
        const float cw = std::cos(w0), a0 = 1.0f + alpha;
        hp_[0] = (1.0f + cw) / 2.0f / a0;
        hp_[1] = -(1.0f + cw) / a0;
        hp_[2] = (1.0f + cw) / 2.0f / a0;
        hp_[3] = -2.0f * cw / a0;
        hp_[4] = (1.0f - alpha) / a0;
        attack_ = std::exp(-1.0f / (look_ * 0.3f));
        release_ = Coef(sr, RELEASE_MS);
        gainCoef_ = Coef(sr, 30.0f);
        detAtt_ = Coef(sr, 10.0f);
        detRel_ = Coef(sr, 300.0f);
        upFall_ = Coef(sr, 10.0f);
        upRise_ = Coef(sr, 500.0f);
        Reset();
        smooth_ = 1.0f;
    }

    void Reset() {
        std::fill(delay_.begin(), delay_.end(), 0.0f);
        std::fill(hpState_.begin(), hpState_.end(), 0.0f);
        dPos_ = dqHead_ = dqCount_ = 0;
        frame_ = 0;
        limGain_ = 1.0f;
        upMs_ = 0.0f;
        upGain_ = 1.0f;
    }

    // Processes an interleaved buffer in place. No allocations or locks.
    void Process(float* buf, size_t frames) {
        using namespace dsp;
        Params& p = P();
        const bool on = p.disabled.load(std::memory_order_relaxed) == 0;
        uint32_t pct = p.boost_percent.load(std::memory_order_relaxed);
        const float g0 = on ? (pct == 0 ? 1.0f : (float)(pct > 1000 ? 1000 : pct) / 100.0f) : 1.0f;
        uint32_t mode = on ? p.mode.load(std::memory_order_relaxed) : 0;
        if (mode > 2) mode = 0;
        const bool hpf = on && (p.flags.load(std::memory_order_relaxed) & FLAG_SMALL_SPEAKERS) != 0;
        const bool sup = mode == 1;
        const float limCeiling = sup ? CEILING * std::pow(10.0f, CLIP_HEADROOM_DB / 20.0f) : CEILING;
        const size_t cap = dqVal_.size();
        float pk = 0.0f, minG = 1.0f;

        for (size_t f = 0; f < frames; ++f) {
            float* fr = buf + f * ch_;
            smooth_ = g0 + (smooth_ - g0) * gainCoef_;
            float g = smooth_;

            if (hpf) {
                for (size_t c = 0; c < ch_; ++c) {
                    float* s = &hpState_[c * 4];
                    float x = fr[c];
                    float y = hp_[0] * x + hp_[1] * s[0] + hp_[2] * s[1] - hp_[3] * s[2] - hp_[4] * s[3];
                    s[1] = s[0];
                    s[0] = x;
                    s[3] = s[2];
                    s[2] = y;
                    fr[c] = y;
                }
            }

            if (mode == 2) {
                for (size_t c = 0; c < ch_; ++c) {
                    float v = fr[c] * g;
                    v = v > 1.0f ? 1.0f : (v < -1.0f ? -1.0f : v);
                    fr[c] = v;
                    pk = std::fmax(pk, std::fabs(v));
                }
                continue;
            }

            if (sup) {
                // upward compressor: quiet parts are lifted to the target, loud ones pass unchanged
                float ms = 0.0f;
                for (size_t c = 0; c < ch_; ++c) ms += fr[c] * fr[c];
                ms = ms / (float)ch_ * g * g;
                float k = ms > upMs_ ? detAtt_ : detRel_;
                upMs_ = ms + (upMs_ - ms) * k;
                float target = std::pow(10.0f, UpwardDb(10.0f * std::log10(upMs_ + 1e-12f)) / 20.0f);
                k = target < upGain_ ? upFall_ : upRise_;
                upGain_ = target + (upGain_ - target) * k;
                g *= upGain_;
            }

            // 1) gain -> delay line, output the frame from 5 ms ago
            float framePeak = 0.0f;
            size_t base = dPos_ * ch_;
            for (size_t c = 0; c < ch_; ++c) {
                float v = fr[c] * g;
                framePeak = std::fmax(framePeak, std::fabs(v));
                fr[c] = delay_[base + c];
                delay_[base + c] = v;
            }
            dPos_ = (dPos_ + 1) % look_;

            // 2) required gain + sliding minimum over the lookahead + hold window
            float req = framePeak > limCeiling ? limCeiling / framePeak : 1.0f;
            while (dqCount_ > 0 && dqIdx_[dqHead_] + window_ < frame_) {
                dqHead_ = (dqHead_ + 1) % cap;
                --dqCount_;
            }
            while (dqCount_ > 0 && dqVal_[(dqHead_ + dqCount_ - 1) % cap] >= req) --dqCount_;
            size_t back = (dqHead_ + dqCount_) % cap;
            dqVal_[back] = req;
            dqIdx_[back] = frame_;
            ++dqCount_;
            ++frame_;

            float target = dqVal_[dqHead_];
            float k = target < limGain_ ? attack_ : release_;
            limGain_ = target + (limGain_ - target) * k;
            minG = std::fmin(minG, limGain_);

            // 3) limiter, (Super Boost) soft clipper, safety clamp
            for (size_t c = 0; c < ch_; ++c) {
                float v = fr[c] * limGain_;
                if (sup) v = SoftClip(v);
                v = v > CEILING ? CEILING : (v < -CEILING ? -CEILING : v);
                fr[c] = v;
                pk = std::fmax(pk, std::fabs(v));
            }
        }

        p.meter_peak.store(pk, std::memory_order_relaxed);
        p.meter_gr_db.store(-20.0f * std::log10(std::fmax(minG, 1e-3f)), std::memory_order_relaxed);
        p.heartbeat.fetch_add(1, std::memory_order_relaxed);
    }

    uint32_t Channels() const { return (uint32_t)ch_; }

private:
    size_t ch_ = 1, look_ = 1, window_ = 1, dPos_ = 0, dqHead_ = 0, dqCount_ = 0;
    uint64_t frame_ = 0;
    std::vector<float> delay_, dqVal_, hpState_;
    std::vector<uint64_t> dqIdx_;
    float hp_[5] = {};
    float limGain_ = 1, smooth_ = 1, upMs_ = 0, upGain_ = 1;
    float attack_ = 0, release_ = 0, gainCoef_ = 0, detAtt_ = 0, detRel_ = 0, upFall_ = 0, upRise_ = 0;
};

// ------------------------------------------------------------------ formats

struct FormatInfo {
    bool valid = false;
    bool isFloat32 = false;
    uint16_t tag = 0, channels = 0, bits = 0;
    uint32_t rate = 0;
};

static FormatInfo Describe(IAudioMediaType* mt) {
    FormatInfo fi;
    if (!mt) return fi;
    const WAVEFORMATEX* wf = mt->GetAudioFormat();
    if (!wf) return fi;
    fi.valid = true;
    fi.tag = wf->wFormatTag;
    fi.channels = wf->nChannels;
    fi.bits = wf->wBitsPerSample;
    fi.rate = wf->nSamplesPerSec;
    bool isFloat = wf->wFormatTag == WAVE_FORMAT_IEEE_FLOAT;
    if (wf->wFormatTag == WAVE_FORMAT_EXTENSIBLE && wf->cbSize >= 22) {
        auto ext = reinterpret_cast<const WAVEFORMATEXTENSIBLE*>(wf);
        isFloat = IsEqualGUID(ext->SubFormat, KSDATAFORMAT_SUBTYPE_IEEE_FLOAT) != 0;
    }
    fi.isFloat32 = isFloat && wf->wBitsPerSample == 32 && wf->nChannels > 0;
    return fi;
}

static void FormatStr(IAudioMediaType* mt, char* out, size_t n) {
    FormatInfo f = Describe(mt);
    if (!mt) snprintf(out, n, "NULL");
    else if (!f.valid) snprintf(out, n, "format=NULL");
    else snprintf(out, n, "tag=%#06x ch=%u rate=%u bits=%u float32=%d", f.tag, f.channels, f.rate, f.bits, f.isFloat32);
}

// ------------------------------------------------------------------ APO

class ATL_NO_VTABLE CBoosterApo : public CComObjectRootEx<CComMultiThreadModel>,
                                  public CComCoClass<CBoosterApo, &CLSID_SoundBoosterApo>,
                                  public IAudioProcessingObject,
                                  public IAudioProcessingObjectRT,
                                  public IAudioProcessingObjectConfiguration,
                                  public IAudioSystemEffects {
public:
    DECLARE_NO_REGISTRY()           // registration is done by the installer (Rust)
    DECLARE_PROTECT_FINAL_CONSTRUCT()
    // CComCoClass defaults to DECLARE_AGGREGATABLE: supports both aggregated and plain creation

    BEGIN_COM_MAP(CBoosterApo)
        COM_INTERFACE_ENTRY(IAudioProcessingObject)
        COM_INTERFACE_ENTRY(IAudioProcessingObjectRT)
        COM_INTERFACE_ENTRY(IAudioProcessingObjectConfiguration)
        COM_INTERFACE_ENTRY(IAudioSystemEffects)
    END_COM_MAP()

    HRESULT FinalConstruct() {
        Count(diag::CREATE_INSTANCE);
        Log("CreateInstance (aggregated=%d)", m_pOuterUnknown != nullptr ? 1 : 0);
        return S_OK;
    }

    void FinalRelease() {
        std::lock_guard<std::mutex> g(m_lock);
        if (m_proc) {
            delete m_proc;
            m_proc = nullptr;
            DecInstances();
        }
        Log("FinalRelease");
    }

    // ---- IAudioProcessingObject
    STDMETHODIMP Reset() override {
        std::lock_guard<std::mutex> g(m_lock);
        if (m_proc) m_proc->Reset();
        return S_OK;
    }

    STDMETHODIMP GetLatency(HNSTIME* t) override {
        if (!t) return E_POINTER;
        *t = (HNSTIME)BoostProcessor::LOOKAHEAD_MS * 10000;
        return S_OK;
    }

    STDMETHODIMP GetRegistrationProperties(APO_REG_PROPERTIES** pp) override {
        if (!pp) return E_POINTER;
        Count(diag::REG_PROPS);
        auto p = static_cast<APO_REG_PROPERTIES*>(CoTaskMemAlloc(sizeof(APO_REG_PROPERTIES)));
        if (!p) return E_OUTOFMEMORY;
        ZeroMemory(p, sizeof *p);
        p->clsid = CLSID_SoundBoosterApo;
        p->Flags = (APO_FLAG)(APO_FLAG_INPLACE | APO_FLAG_DEFAULT);
        wcscpy_s(p->szFriendlyName, L"Sound Booster");
        wcscpy_s(p->szCopyrightInfo, L"Sound Booster");
        p->u32MajorVersion = 1;
        p->u32MinInputConnections = p->u32MaxInputConnections = 1;
        p->u32MinOutputConnections = p->u32MaxOutputConnections = 1;
        p->u32MaxInstances = 0xFFFFFFFF;
        p->u32NumAPOInterfaces = 1;
        p->iidAPOInterfaceList[0] = __uuidof(IAudioProcessingObject);
        *pp = p;
        return S_OK;
    }

    STDMETHODIMP Initialize(UINT32 cb, BYTE* data) override {
        Count(diag::INITIALIZE);
        Log("Initialize cbDataSize=%u", cb);
        (void)data;
        return S_OK;
    }

    STDMETHODIMP IsInputFormatSupported(IAudioMediaType* opp, IAudioMediaType* req, IAudioMediaType** out) override {
        Count(diag::IN_FORMAT_CALLS);
        return CheckFormat("Input", diag::IN_FORMAT_REJECTS, opp, req, out);
    }

    STDMETHODIMP IsOutputFormatSupported(IAudioMediaType* opp, IAudioMediaType* req, IAudioMediaType** out) override {
        Count(diag::OUT_FORMAT_CALLS);
        return CheckFormat("Output", diag::OUT_FORMAT_REJECTS, opp, req, out);
    }

    STDMETHODIMP GetInputChannelCount(UINT32* n) override {
        if (!n) return E_POINTER;
        std::lock_guard<std::mutex> g(m_lock);
        *n = m_channels;
        return S_OK;
    }

    // ---- IAudioProcessingObjectConfiguration
    STDMETHODIMP LockForProcess(UINT32 nIn, APO_CONNECTION_DESCRIPTOR** in, UINT32 nOut,
                                APO_CONNECTION_DESCRIPTOR** out) override {
        Count(diag::LOCK_CALLS);
        if (nIn == 0 || nOut == 0 || !in || !in[0]) {
            Count(diag::LOCK_FAILS);
            Log("LockForProcess FAILED: invalid args in=%u out=%u", nIn, nOut);
            return E_INVALIDARG;
        }
        (void)out;
        IAudioMediaType* mt = in[0]->pFormat;
        FormatInfo f = Describe(mt);
        char s[160];
        FormatStr(mt, s, sizeof s);

        std::lock_guard<std::mutex> g(m_lock);
        bool relock = m_locked;
        P().diag[diag::LAST_LOCK] = f.channels | ((uint32_t)(f.bits & 0xFF) << 8) | ((uint32_t)f.isFloat32 << 16) |
                                    ((nIn > 15 ? 15 : nIn) << 20) | ((nOut > 15 ? 15 : nOut) << 24) |
                                    ((uint32_t)relock << 28);
        if (m_proc) {
            delete m_proc;
            m_proc = nullptr;
        }
        // Never refuse the audio engine: otherwise the device's audio disappears entirely.
        // If the format isn't float32, audio passes through unchanged.
        if (f.isFloat32) m_proc = new (std::nothrow) BoostProcessor(f.rate, f.channels);
        m_channels = f.channels;
        if (!relock) {
            m_locked = true;
            P().instances.fetch_add(1);
        }
        Log("LockForProcess OK [%s] maxFrames=%u relock=%d processing=%d", s, in[0]->u32MaxFrameCount, relock,
            m_proc != nullptr);
        return S_OK;
    }

    STDMETHODIMP UnlockForProcess() override {
        Count(diag::UNLOCK_CALLS);
        std::lock_guard<std::mutex> g(m_lock);
        if (m_proc) {
            delete m_proc;
            m_proc = nullptr;
        }
        if (m_locked) {
            m_locked = false;
            DecInstances();
        }
        Log("UnlockForProcess");
        return S_OK;
    }

    // ---- IAudioProcessingObjectRT (real-time thread: never wait on a lock)
    STDMETHODIMP_(void) APOProcess(UINT32 nIn, APO_CONNECTION_PROPERTY** in, UINT32 nOut,
                                   APO_CONNECTION_PROPERTY** out) override {
        if (nIn == 0 || nOut == 0 || !in || !out || !in[0] || !out[0]) return;
        APO_CONNECTION_PROPERTY* i = in[0];
        APO_CONNECTION_PROPERTY* o = out[0];
        o->u32ValidFrameCount = i->u32ValidFrameCount;
        o->u32BufferFlags = i->u32BufferFlags;

        std::unique_lock<std::mutex> g(m_lock, std::try_to_lock);
        if (!g.owns_lock() || !m_proc) return;  // in-place: audio passes through unchanged
        const size_t frames = i->u32ValidFrameCount;
        const size_t n = frames * m_proc->Channels();
        float* src = reinterpret_cast<float*>(i->pBuffer);
        float* dst = reinterpret_cast<float*>(o->pBuffer);
        if (!dst || n == 0) return;
        if (i->u32BufferFlags == BUFFER_SILENT || !src) {
            ZeroMemory(dst, n * sizeof(float));  // a "silent" buffer may contain junk
        } else if (src != dst) {
            memcpy(dst, src, n * sizeof(float));
        }
        m_proc->Process(dst, frames);
        o->u32BufferFlags = BUFFER_VALID;
        if (!m_firstLogged) {
            m_firstLogged = true;
            // Log writes to a file — only once, so the real-time thread isn't slowed down
            Log("APOProcess: first buffer processed (%u frames)", (unsigned)frames);
        }
    }

    STDMETHODIMP_(UINT32) CalcInputFrames(UINT32 n) override { return n; }
    STDMETHODIMP_(UINT32) CalcOutputFrames(UINT32 n) override { return n; }

private:
    HRESULT CheckFormat(const char* dir, int rejectCounter, IAudioMediaType* opp, IAudioMediaType* req,
                        IAudioMediaType** out) {
        if (!out) return E_POINTER;
        *out = nullptr;
        if (!req) return E_POINTER;
        FormatInfo r = Describe(req);
        FormatInfo o = Describe(opp);
        HRESULT hr;
        IAudioMediaType* result = nullptr;
        if (!r.isFloat32) {
            hr = APOERR_FORMAT_NOT_SUPPORTED;
        } else if (o.valid && (o.channels != r.channels || o.rate != r.rate)) {
            // In-place effect: suggest the opposite side's format if it is float32
            if (o.isFloat32) {
                result = opp;
                hr = S_FALSE;
            } else {
                hr = APOERR_FORMAT_NOT_SUPPORTED;
            }
        } else {
            result = req;
            hr = S_OK;
        }
        if (result) {
            result->AddRef();
            *out = result;
        }
        if (FAILED(hr)) {
            Count(rejectCounter);
            P().diag[diag::LAST_REJECT_TAG] = r.tag | ((uint32_t)r.bits << 16);
            P().diag[diag::LAST_REJECT_CH_RATE] = r.channels | (r.rate << 8);
        }
        char rs[160], os[160];
        FormatStr(req, rs, sizeof rs);
        FormatStr(opp, os, sizeof os);
        Log("Is%sFormatSupported -> %#lx | requested: %s | opposite: %s", dir, (unsigned long)hr, rs, os);
        return hr;
    }

    static void DecInstances() {
        uint32_t v = P().instances.load();
        while (v > 0 && !P().instances.compare_exchange_weak(v, v - 1)) {
        }
    }

    std::mutex m_lock;
    BoostProcessor* m_proc = nullptr;
    UINT32 m_channels = 0;
    bool m_locked = false;
    bool m_firstLogged = false;
};

OBJECT_ENTRY_AUTO(CLSID_SoundBoosterApo, CBoosterApo)

// ------------------------------------------------------------------ DLL module

class CSoundBoosterModule : public CAtlDllModuleT<CSoundBoosterModule> {};
CSoundBoosterModule _AtlModule;

extern "C" BOOL WINAPI DllMain(HINSTANCE, DWORD reason, LPVOID reserved) {
    return _AtlModule.DllMain(reason, reserved);
}

STDAPI DllGetClassObject(REFCLSID rclsid, REFIID riid, LPVOID* ppv) {
    Count(diag::GET_CLASS_OBJECT);
    HRESULT hr = _AtlModule.DllGetClassObject(rclsid, riid, ppv);
    wchar_t exe[MAX_PATH] = {};
    GetModuleFileNameW(nullptr, exe, MAX_PATH);
    Log("DllGetClassObject riid=%08lx-... -> %#lx exe=%ls", riid.Data1, (unsigned long)hr, exe);
    return hr;
}

STDAPI DllCanUnloadNow() {
    // shared memory stays mapped until the process exits — don't let the DLL unload
    return S_FALSE;
}
