// Tests the APO DLL the way the Windows audio engine uses it:
// aggregated creation (outer IUnknown), format negotiation, Lock/Process/Unlock.
// Usage: test_apo.exe <path to SoundBoosterApo.dll>. Exit code 0 = all good.

#include <windows.h>
#include <mmreg.h>
#include <ks.h>
#include <ksmedia.h>
#include <audioenginebaseapo.h>
#include <cmath>
#include <cstdio>
#include <vector>

static const CLSID CLSID_SoundBoosterApo = {0x59fc823c, 0xcc25, 0x43be, {0x97, 0x3d, 0xfa, 0x49, 0xda, 0x34, 0x54, 0x8a}};
static int g_failures = 0;

#define CHECK(cond, msg)                                         \
    do {                                                         \
        if (cond) printf("  ok   %s\n", msg);                    \
        else { printf("  FAIL %s (line %d)\n", msg, __LINE__); ++g_failures; } \
    } while (0)

// ---- minimal IAudioMediaType
class FakeType : public IAudioMediaType {
    LONG m_ref = 1;
    WAVEFORMATEXTENSIBLE m_wf{};

public:
    FakeType(bool isFloat, WORD bits, WORD ch, DWORD rate, bool extensible = false) {
        WAVEFORMATEX& f = m_wf.Format;
        f.wFormatTag = extensible ? WAVE_FORMAT_EXTENSIBLE : (isFloat ? WAVE_FORMAT_IEEE_FLOAT : WAVE_FORMAT_PCM);
        f.nChannels = ch;
        f.nSamplesPerSec = rate;
        f.wBitsPerSample = bits;
        f.nBlockAlign = ch * bits / 8;
        f.nAvgBytesPerSec = rate * f.nBlockAlign;
        f.cbSize = extensible ? 22 : 0;
        if (extensible) {
            m_wf.Samples.wValidBitsPerSample = bits;
            m_wf.dwChannelMask = KSAUDIO_SPEAKER_STEREO;
            m_wf.SubFormat = isFloat ? KSDATAFORMAT_SUBTYPE_IEEE_FLOAT : KSDATAFORMAT_SUBTYPE_PCM;
        }
    }
    STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override {
        if (riid == __uuidof(IUnknown) || riid == __uuidof(IAudioMediaType)) {
            *ppv = this;
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    STDMETHODIMP_(ULONG) AddRef() override { return InterlockedIncrement(&m_ref); }
    STDMETHODIMP_(ULONG) Release() override {
        LONG r = InterlockedDecrement(&m_ref);
        if (!r) delete this;
        return r;
    }
    STDMETHODIMP IsCompressedFormat(BOOL* p) override { *p = FALSE; return S_OK; }
    STDMETHODIMP IsEqual(IAudioMediaType*, DWORD* f) override { *f = 0; return S_OK; }
    const WAVEFORMATEX* STDMETHODCALLTYPE GetAudioFormat() override { return &m_wf.Format; }
    STDMETHODIMP GetUncompressedAudioFormat(UNCOMPRESSEDAUDIOFORMAT*) override { return E_NOTIMPL; }
};

// ---- outer object that aggregates the APO (as audiodg does)
class Outer : public IUnknown {
    LONG m_ref = 1;

public:
    IUnknown* inner = nullptr;
    static LONG alive;
    Outer() { ++alive; }
    ~Outer() {
        // aggregation rule: stabilize our own refcount before releasing the inner object
        m_ref = 1;
        if (inner) inner->Release();
        --alive;
    }
    STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override {
        if (riid == __uuidof(IUnknown)) {
            *ppv = this;
            AddRef();
            return S_OK;
        }
        return inner ? inner->QueryInterface(riid, ppv) : E_NOINTERFACE;
    }
    STDMETHODIMP_(ULONG) AddRef() override { return InterlockedIncrement(&m_ref); }
    STDMETHODIMP_(ULONG) Release() override {
        LONG r = InterlockedDecrement(&m_ref);
        if (!r) delete this;
        return r;
    }
};
LONG Outer::alive = 0;

static float RunTone(IAudioProcessingObjectRT* rt, float amp, int buffers) {
    const UINT32 frames = 480;
    std::vector<float> buf(frames * 2);
    APO_CONNECTION_PROPERTY prop{};
    prop.pBuffer = (UINT_PTR)buf.data();
    prop.u32ValidFrameCount = frames;
    prop.u32BufferFlags = BUFFER_VALID;
    prop.u32Signature = APO_CONNECTION_PROPERTY_SIGNATURE;
    APO_CONNECTION_PROPERTY* pin = &prop;
    APO_CONNECTION_PROPERTY* pout = &prop;
    float peak = 0;
    static uint64_t n = 0;
    for (int b = 0; b < buffers; ++b) {
        for (UINT32 i = 0; i < frames; ++i, ++n) {
            float v = amp * (float)std::sin(2.0 * 3.141592653589793 * 440.0 * (double)n / 48000.0);
            buf[i * 2] = buf[i * 2 + 1] = v;
        }
        prop.u32BufferFlags = BUFFER_VALID;
        rt->APOProcess(1, &pin, 1, &pout);
        if (b >= buffers / 2)
            for (float x : buf) peak = std::fmax(peak, std::fabs(x));
    }
    return peak;
}

static void TestInstance(IUnknown* unk, const char* label) {
    printf("[%s]\n", label);
    IAudioProcessingObject* apo = nullptr;
    IAudioProcessingObjectRT* rt = nullptr;
    IAudioProcessingObjectConfiguration* cfg = nullptr;
    IAudioSystemEffects* sfx = nullptr;
    CHECK(SUCCEEDED(unk->QueryInterface(&apo)), "QI IAudioProcessingObject");
    CHECK(SUCCEEDED(unk->QueryInterface(&rt)), "QI IAudioProcessingObjectRT");
    CHECK(SUCCEEDED(unk->QueryInterface(&cfg)), "QI IAudioProcessingObjectConfiguration");
    CHECK(SUCCEEDED(unk->QueryInterface(&sfx)), "QI IAudioSystemEffects");
    if (!apo || !rt || !cfg || !sfx) return;

    // COM identity: QI(IUnknown) from any interface returns the same object
    IUnknown *u1 = nullptr, *u2 = nullptr;
    apo->QueryInterface(IID_PPV_ARGS(&u1));
    rt->QueryInterface(IID_PPV_ARGS(&u2));
    CHECK(u1 && u1 == u2, "COM identity");
    if (u1) u1->Release();
    if (u2) u2->Release();

    APO_REG_PROPERTIES* props = nullptr;
    CHECK(SUCCEEDED(apo->GetRegistrationProperties(&props)) && props && props->clsid == CLSID_SoundBoosterApo,
          "GetRegistrationProperties");
    if (props) CoTaskMemFree(props);
    BYTE init[64] = {};
    CHECK(SUCCEEDED(apo->Initialize(sizeof init, init)), "Initialize");

    FakeType* f32 = new FakeType(true, 32, 2, 48000);
    FakeType* f32ext = new FakeType(true, 32, 2, 48000, true);
    FakeType* pcm24 = new FakeType(false, 24, 2, 48000);
    FakeType* pcm16 = new FakeType(false, 16, 2, 48000);
    FakeType* f32_44 = new FakeType(true, 32, 2, 44100);
    IAudioMediaType* out = nullptr;

    CHECK(apo->IsInputFormatSupported(nullptr, f32, &out) == S_OK && out == f32, "float32 accepted");
    if (out) out->Release(), out = nullptr;
    CHECK(apo->IsInputFormatSupported(nullptr, f32ext, &out) == S_OK, "float32 EXTENSIBLE accepted");
    if (out) out->Release(), out = nullptr;
    CHECK(apo->IsInputFormatSupported(pcm24, f32, &out) == S_OK, "float32 with PCM24 opposite accepted");
    if (out) out->Release(), out = nullptr;
    CHECK(apo->IsOutputFormatSupported(f32, f32, &out) == S_OK, "output float32 accepted");
    if (out) out->Release(), out = nullptr;
    CHECK(FAILED(apo->IsInputFormatSupported(nullptr, pcm16, &out)) && !out, "int16 rejected");
    CHECK(apo->IsInputFormatSupported(f32_44, f32, &out) == S_FALSE && out == f32_44, "rate mismatch -> S_FALSE + suggestion");
    if (out) out->Release(), out = nullptr;

    APO_CONNECTION_DESCRIPTOR desc{};
    desc.Type = APO_CONNECTION_BUFFER_TYPE_EXTERNAL;
    desc.pFormat = f32;
    desc.u32MaxFrameCount = 480;
    desc.u32Signature = APO_CONNECTION_DESCRIPTOR_SIGNATURE;
    APO_CONNECTION_DESCRIPTOR* pd = &desc;
    CHECK(SUCCEEDED(cfg->LockForProcess(1, &pd, 1, &pd)), "LockForProcess");
    UINT32 ch = 0;
    apo->GetInputChannelCount(&ch);
    CHECK(ch == 2, "GetInputChannelCount == 2");

    float p1 = RunTone(rt, 0.05f, 100);
    printf("       0.05 @500%% -> peak %.4f\n", p1);
    CHECK(std::fabs(p1 - 0.25f) < 0.01f, "boost x5 without distortion");
    float p2 = RunTone(rt, 0.9f, 100);
    printf("       0.90 @500%% -> peak %.4f\n", p2);
    CHECK(p2 <= 0.9701f && p2 > 0.9f, "limiter keeps peak <= 0.97");

    // a silent buffer full of junk must become zeros
    {
        std::vector<float> junk(960, 0.7f);
        APO_CONNECTION_PROPERTY prop{};
        prop.pBuffer = (UINT_PTR)junk.data();
        prop.u32ValidFrameCount = 480;
        prop.u32BufferFlags = BUFFER_SILENT;
        prop.u32Signature = APO_CONNECTION_PROPERTY_SIGNATURE;
        APO_CONNECTION_PROPERTY* pp = &prop;
        for (int k = 0; k < 10; ++k) {
            std::fill(junk.begin(), junk.end(), 0.7f);
            prop.u32BufferFlags = BUFFER_SILENT;
            rt->APOProcess(1, &pp, 1, &pp);
        }
        float mx = 0;
        for (float x : junk) mx = std::fmax(mx, std::fabs(x));
        CHECK(mx == 0.0f, "silent buffer zeroed");
    }

    CHECK(SUCCEEDED(cfg->LockForProcess(1, &pd, 1, &pd)), "re-lock tolerated");
    CHECK(SUCCEEDED(cfg->UnlockForProcess()), "UnlockForProcess");
    CHECK(SUCCEEDED(cfg->UnlockForProcess()), "double unlock tolerated");

    // non-float format -> Lock doesn't fail, audio passes through unchanged
    desc.pFormat = pcm16;
    CHECK(SUCCEEDED(cfg->LockForProcess(1, &pd, 1, &pd)), "Lock with PCM16 -> passthrough");
    CHECK(SUCCEEDED(cfg->UnlockForProcess()), "Unlock after passthrough");

    // processing without Lock must not crash
    RunTone(rt, 0.5f, 2);
    CHECK(true, "APOProcess without lock is harmless");

    f32->Release(); f32ext->Release(); pcm24->Release(); pcm16->Release(); f32_44->Release();
    sfx->Release(); cfg->Release(); rt->Release(); apo->Release();
}

int wmain(int argc, wchar_t** argv) {
    if (argc < 2) {
        printf("usage: test_apo.exe <SoundBoosterApo.dll>\n");
        return 2;
    }
    SetEnvironmentVariableW(L"SOUNDBOOSTER_TEST_PERCENT", L"500");
    CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    HMODULE dll = LoadLibraryW(argv[1]);
    if (!dll) {
        printf("FAIL LoadLibrary %lu\n", GetLastError());
        return 1;
    }
    auto getClass = (HRESULT(STDAPICALLTYPE*)(REFCLSID, REFIID, void**))GetProcAddress(dll, "DllGetClassObject");
    if (!getClass) {
        printf("FAIL no DllGetClassObject export\n");
        return 1;
    }
    IClassFactory* cf = nullptr;
    HRESULT hr = getClass(CLSID_SoundBoosterApo, IID_PPV_ARGS(&cf));
    printf("DllGetClassObject -> %#lx\n", (unsigned long)hr);
    if (FAILED(hr)) return 1;

    // 1) aggregated creation — exactly what audiodg.exe does
    {
        Outer* outer = new Outer();
        hr = cf->CreateInstance(outer, IID_IUnknown, (void**)&outer->inner);
        printf("CreateInstance(aggregated) -> %#lx\n", (unsigned long)hr);
        CHECK(SUCCEEDED(hr) && outer->inner, "aggregated CreateInstance");
        if (SUCCEEDED(hr)) TestInstance(outer, "aggregated");
        outer->Release();
        CHECK(Outer::alive == 0, "outer and inner destroyed");
    }

    // 2) plain creation
    {
        IUnknown* unk = nullptr;
        hr = cf->CreateInstance(nullptr, IID_IUnknown, (void**)&unk);
        CHECK(SUCCEEDED(hr), "plain CreateInstance");
        if (unk) {
            TestInstance(unk, "plain");
            unk->Release();
        }
    }
    cf->Release();
    printf(g_failures ? "\n%d FAILURE(S)\n" : "\nALL PASSED\n", g_failures);
    return g_failures ? 1 : 0;
}
