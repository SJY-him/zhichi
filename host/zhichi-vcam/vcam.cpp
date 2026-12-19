#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include "shared_layout.h"
#include <mfapi.h>
#include <ks.h>
#include <ksmedia.h>
#include <ksproxy.h>
#include <mfidl.h>
#include <mferror.h>
#include <wrl/client.h>
#include <atomic>
#include <mutex>
#include <new>

using Microsoft::WRL::ComPtr;
namespace {
constexpr CLSID CameraId = {0x7c5d8a21, 0x4b39, 0x4e8a, {0x9f,0x12,0x6a,0x3e,0x7b,0x4c,0x91,0x01}};
constexpr wchar_t Key[] = L"SOFTWARE\\Classes\\CLSID\\{7C5D8A21-4B39-4E8A-9F12-6A3E7B4C9101}";
constexpr DWORD W = ZHICHI_VCAM_WIDTH, H = ZHICHI_VCAM_HEIGHT, Bytes = ZHICHI_VCAM_NV12_BYTES;
std::atomic<long> objects{};
HMODULE module;

#define CHECK(expr) do { HRESULT hr_ = (expr); if (FAILED(hr_)) return hr_; } while (0)

// Keep one controlling IUnknown across the interface inheritance chains.
template<class Primary, class... Others>
class Object : public Primary, public Others... {
    std::atomic<ULONG> refs{1};
protected:
    Object() { ++objects; }
    virtual ~Object() { --objects; }
public:
    STDMETHODIMP_(ULONG) AddRef() override { return ++refs; }
    STDMETHODIMP_(ULONG) Release() override {
        ULONG n = --refs;
        if (!n) delete this;
        return n;
    }
    STDMETHODIMP QueryInterface(REFIID id, void** result) override {
        if (!result) return E_POINTER;
        *result = nullptr;
        if (id == IID_IUnknown) *result = static_cast<Primary*>(this);
        else {
            match<Primary>(id, result);
            (match<Others>(id, result), ...);
            match<IMFAttributes>(id, result);
            match<IMFMediaEventGenerator>(id, result);
            match<IMFMediaSource>(id, result);
            match<IMFMediaStream>(id, result);
        }
        if (!*result) return E_NOINTERFACE;
        AddRef();
        return S_OK;
    }
private:
    template<class T> void match(REFIID id, void** result) {
        if constexpr (std::is_base_of_v<T, Object>)
            if (id == __uuidof(T)) *result = static_cast<T*>(this);
    }
};

// Delegate storage only. QI(IMFAttributes) must preserve COM identity.
template<class Base>
class Attributes : public Base {
public:
    ComPtr<IMFAttributes> attrs;
    STDMETHODIMP GetItem(REFGUID k, PROPVARIANT* v) override { return attrs->GetItem(k,v); }
    STDMETHODIMP GetItemType(REFGUID k, MF_ATTRIBUTE_TYPE* v) override { return attrs->GetItemType(k,v); }
    STDMETHODIMP CompareItem(REFGUID k, REFPROPVARIANT v, BOOL* b) override { return attrs->CompareItem(k,v,b); }
    STDMETHODIMP Compare(IMFAttributes* a, MF_ATTRIBUTES_MATCH_TYPE m, BOOL* b) override { return attrs->Compare(a,m,b); }
    STDMETHODIMP GetUINT32(REFGUID k, UINT32* v) override { return attrs->GetUINT32(k,v); }
    STDMETHODIMP GetUINT64(REFGUID k, UINT64* v) override { return attrs->GetUINT64(k,v); }
    STDMETHODIMP GetDouble(REFGUID k, double* v) override { return attrs->GetDouble(k,v); }
    STDMETHODIMP GetGUID(REFGUID k, GUID* v) override { return attrs->GetGUID(k,v); }
    STDMETHODIMP GetStringLength(REFGUID k, UINT32* n) override { return attrs->GetStringLength(k,n); }
    STDMETHODIMP GetString(REFGUID k, LPWSTR v, UINT32 n, UINT32* l) override { return attrs->GetString(k,v,n,l); }
    STDMETHODIMP GetAllocatedString(REFGUID k, LPWSTR* v, UINT32* n) override { return attrs->GetAllocatedString(k,v,n); }
    STDMETHODIMP GetBlobSize(REFGUID k, UINT32* n) override { return attrs->GetBlobSize(k,n); }
    STDMETHODIMP GetBlob(REFGUID k, UINT8* v, UINT32 n, UINT32* l) override { return attrs->GetBlob(k,v,n,l); }
    STDMETHODIMP GetAllocatedBlob(REFGUID k, UINT8** v, UINT32* n) override { return attrs->GetAllocatedBlob(k,v,n); }
    STDMETHODIMP GetUnknown(REFGUID k, REFIID id, void** v) override { return attrs->GetUnknown(k,id,v); }
    STDMETHODIMP SetItem(REFGUID k, REFPROPVARIANT v) override { return attrs->SetItem(k,v); }
    STDMETHODIMP DeleteItem(REFGUID k) override { return attrs->DeleteItem(k); }
    STDMETHODIMP DeleteAllItems() override { return attrs->DeleteAllItems(); }
    STDMETHODIMP SetUINT32(REFGUID k, UINT32 v) override { return attrs->SetUINT32(k,v); }
    STDMETHODIMP SetUINT64(REFGUID k, UINT64 v) override { return attrs->SetUINT64(k,v); }
    STDMETHODIMP SetDouble(REFGUID k, double v) override { return attrs->SetDouble(k,v); }
    STDMETHODIMP SetGUID(REFGUID k, REFGUID v) override { return attrs->SetGUID(k,v); }
    STDMETHODIMP SetString(REFGUID k, LPCWSTR v) override { return attrs->SetString(k,v); }
    STDMETHODIMP SetBlob(REFGUID k, const UINT8* v, UINT32 n) override { return attrs->SetBlob(k,v,n); }
    STDMETHODIMP SetUnknown(REFGUID k, IUnknown* v) override { return attrs->SetUnknown(k,v); }
    STDMETHODIMP LockStore() override { return attrs->LockStore(); }
    STDMETHODIMP UnlockStore() override { return attrs->UnlockStore(); }
    STDMETHODIMP GetCount(UINT32* n) override { return attrs->GetCount(n); }
    STDMETHODIMP GetItemByIndex(UINT32 i, GUID* k, PROPVARIANT* v) override { return attrs->GetItemByIndex(i,k,v); }
    STDMETHODIMP CopyAllItems(IMFAttributes* a) override { return attrs->CopyAllItems(a); }
};

template<class Interface, class... Extra>
class Events : public Attributes<Object<Interface, IMFAttributes, IKsControl, Extra...>> {
protected:
    std::mutex lock;
    bool closed = false;
    ComPtr<IMFMediaEventQueue> events;
    HRESULT initQueue() {
        CHECK(MFCreateAttributes(&this->attrs, 8));
        return MFCreateEventQueue(&events);
    }
public:
    // The queue remains valid through Shutdown. Never hold lock during a blocking GetEvent.
    STDMETHODIMP GetEvent(DWORD flags, IMFMediaEvent** e) override { return events->GetEvent(flags,e); }
    STDMETHODIMP BeginGetEvent(IMFAsyncCallback* cb, IUnknown* state) override {
        return events->BeginGetEvent(cb,state);
    }
    STDMETHODIMP EndGetEvent(IMFAsyncResult* r, IMFMediaEvent** e) override { return events->EndGetEvent(r,e); }
    STDMETHODIMP QueueEvent(MediaEventType t, REFGUID id, HRESULT hr, const PROPVARIANT* v) override {
        return events->QueueEventParamVar(t,id,hr,v);
    }
    STDMETHODIMP KsProperty(PKSPROPERTY, ULONG, LPVOID, ULONG, ULONG*) override {
        return HRESULT_FROM_WIN32(ERROR_SET_NOT_FOUND);
    }
    STDMETHODIMP KsMethod(PKSMETHOD, ULONG, LPVOID, ULONG, ULONG*) override {
        return HRESULT_FROM_WIN32(ERROR_SET_NOT_FOUND);
    }
    STDMETHODIMP KsEvent(PKSEVENT, ULONG, LPVOID, ULONG, ULONG*) override {
        return HRESULT_FROM_WIN32(ERROR_SET_NOT_FOUND);
    }
};

class FrameReader {
    const ZhichiVCamSharedHeader* header = nullptr;
public:
    ~FrameReader() { close(); }
    void close() {
        if (header) UnmapViewOfFile(header);
        header = nullptr;
    }
    void copy(BYTE* dst) {
        if (!header) {
            HANDLE h = OpenFileMappingW(FILE_MAP_READ, FALSE, ZHICHI_VCAM_NAME);
            if (h) {
                header = static_cast<const ZhichiVCamSharedHeader*>(
                    MapViewOfFile(h, FILE_MAP_READ, 0, 0, sizeof(*header) + 2 * Bytes));
                CloseHandle(h);
            }
        }
        if (header && header->magic == ZHICHI_VCAM_MAGIC && header->version == ZHICHI_VCAM_VERSION &&
            header->width == W && header->height == H && header->active == 1) {
            // Read-only views cannot use Interlocked operations. Aligned x64 loads plus
            // barriers pair with the writer's release stores. Retry on a concurrent flip.
            for (int i = 0; i < 2; ++i) {
                LONG64 seq = header->frame_seq;
                LONG slot = header->active_slot;
                if (!seq || (slot != 0 && slot != 1)) break;
                MemoryBarrier();
                memcpy(dst, reinterpret_cast<const BYTE*>(header + 1) + slot * Bytes, Bytes);
                MemoryBarrier();
                if (seq == header->frame_seq && slot == header->active_slot && header->active == 1) return;
            }
        }
        if (header && !header->active) close();
        memset(dst, 16, W * H);
        memset(dst + W * H, 128, Bytes - W * H);
    }
};

class MediaStream final : public Events<IMFMediaStream2> {
    ComPtr<IMFMediaSource> source;
    ComPtr<IMFStreamDescriptor> descriptor;
    MF_STREAM_STATE state = MF_STREAM_STATE_STOPPED;
    FrameReader reader;
    LONGLONG next = 0;
    DWORD workQueue = 0;
    UINT64 generation = 0;

    class Request final : public Object<IMFAsyncCallback> {
        ComPtr<MediaStream> owner;
        UINT64 generation;
    public:
        Request(MediaStream* stream, UINT64 gen) : owner(stream), generation(gen) {}
        STDMETHODIMP GetParameters(DWORD*, DWORD*) override { return E_NOTIMPL; }
        STDMETHODIMP Invoke(IMFAsyncResult* r) override {
            HRESULT hr = owner->deliver(generation, r->GetStateNoAddRef());
            if (FAILED(hr)) owner->QueueEvent(MEError, GUID_NULL, hr, nullptr);
            return S_OK;
        }
    };

    HRESULT deliver(UINT64 gen, IUnknown* token) {
        std::unique_lock guard(lock);
        if (closed || gen != generation || state != MF_STREAM_STATE_RUNNING) return S_OK;
        // MFGetSystemTime is QPC in 100 ns units. A serial queue preserves token order
        // and keeps pacing off the FrameServer caller and outside the state lock.
        constexpr LONGLONG duration = 333333;
        LONGLONG now = MFGetSystemTime();
        while (next > now) {
            DWORD ms = static_cast<DWORD>((next - now + 9999) / 10000);
            guard.unlock();
            Sleep(ms);
            guard.lock();
            if (closed || gen != generation || state != MF_STREAM_STATE_RUNNING) return S_OK;
            now = MFGetSystemTime();
        }
        next = (next && now - next < duration ? next : now) + duration;
        ComPtr<IMFMediaBuffer> buffer;
        CHECK(MFCreate2DMediaBuffer(W, H, MFVideoFormat_NV12.Data1, FALSE, &buffer));
        BYTE* dst = nullptr;
        DWORD size = 0;
        CHECK(buffer->Lock(&dst, &size, nullptr));
        if (size >= Bytes) reader.copy(dst);
        CHECK(buffer->Unlock());
        if (size < Bytes) return MF_E_BUFFERTOOSMALL;
        CHECK(buffer->SetCurrentLength(Bytes));
        ComPtr<IMFSample> sample;
        CHECK(MFCreateSample(&sample));
        CHECK(sample->AddBuffer(buffer.Get()));
        CHECK(sample->SetSampleTime(now));
        CHECK(sample->SetSampleDuration(duration));
        CHECK(sample->SetUINT32(MFSampleExtension_CleanPoint, TRUE));
        if (token) CHECK(sample->SetUnknown(MFSampleExtension_Token, token));
        return events->QueueEventParamUnk(MEMediaSample, GUID_NULL, S_OK, sample.Get());
    }

public:
    ~MediaStream() override { if (workQueue) MFUnlockWorkQueue(workQueue); }
    HRESULT init() {
        CHECK(initQueue());
        CHECK(MFAllocateSerialWorkQueue(MFASYNC_CALLBACK_QUEUE_MULTITHREADED, &workQueue));
        ComPtr<IMFMediaType> type;
        CHECK(MFCreateMediaType(&type));
        CHECK(type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video));
        CHECK(type->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_NV12));
        CHECK(MFSetAttributeSize(type.Get(), MF_MT_FRAME_SIZE, W, H));
        CHECK(MFSetAttributeRatio(type.Get(), MF_MT_FRAME_RATE, 30, 1));
        CHECK(MFSetAttributeRatio(type.Get(), MF_MT_PIXEL_ASPECT_RATIO, 1, 1));
        CHECK(type->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive));
        CHECK(type->SetUINT32(MF_MT_DEFAULT_STRIDE, W));
        CHECK(type->SetUINT32(MF_MT_SAMPLE_SIZE, Bytes));
        CHECK(type->SetUINT32(MF_MT_FIXED_SIZE_SAMPLES, TRUE));
        CHECK(type->SetUINT32(MF_MT_ALL_SAMPLES_INDEPENDENT, TRUE));
        IMFMediaType* types[] = {type.Get()};
        CHECK(MFCreateStreamDescriptor(0, 1, types, &descriptor));
        ComPtr<IMFMediaTypeHandler> handler;
        CHECK(descriptor->GetMediaTypeHandler(&handler));
        CHECK(handler->SetCurrentMediaType(type.Get()));
        CHECK(SetUINT32(MF_DEVICESTREAM_STREAM_ID, 0));
        CHECK(SetGUID(MF_DEVICESTREAM_STREAM_CATEGORY, PINNAME_VIDEO_CAPTURE));
        CHECK(SetUINT32(MF_DEVICESTREAM_TRANSFORM_STREAM_ID, 0));
        CHECK(SetUINT32(MF_DEVICESTREAM_FRAMESERVER_SHARED, TRUE));
        return CopyAllItems(descriptor.Get());
    }
    void attach(IMFMediaSource* s) { source = s; }
    void shutdown() {
        std::lock_guard guard(lock);
        closed = true;
        events->Shutdown();
        reader.close();
        source.Reset();
    }
    STDMETHODIMP GetMediaSource(IMFMediaSource** s) override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        return s ? source.CopyTo(s) : E_POINTER;
    }
    STDMETHODIMP GetStreamDescriptor(IMFStreamDescriptor** d) override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        return d ? descriptor.CopyTo(d) : E_POINTER;
    }
    STDMETHODIMP RequestSample(IUnknown* token) override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        if (state != MF_STREAM_STATE_RUNNING) return MF_E_INVALIDREQUEST;
        ComPtr<Request> r;
        r.Attach(new (std::nothrow) Request(this, generation));
        if (!r) return E_OUTOFMEMORY;
        return MFPutWorkItem(workQueue, r.Get(), token);
    }
    STDMETHODIMP SetStreamState(MF_STREAM_STATE value) override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        if (value != MF_STREAM_STATE_RUNNING && value != MF_STREAM_STATE_PAUSED &&
            value != MF_STREAM_STATE_STOPPED) return E_INVALIDARG;
        if (state != value) {
            ++generation;
            state = value;
            next = 0;
            if (state == MF_STREAM_STATE_STOPPED) reader.close();
        }
        return S_OK;
    }
    STDMETHODIMP GetStreamState(MF_STREAM_STATE* value) override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        if (!value) return E_POINTER;
        *value = state;
        return S_OK;
    }
};

class MediaSource final : public Events<IMFMediaSourceEx, IMFGetService, IMFSampleAllocatorControl> {
    ComPtr<MediaStream> stream;
    ComPtr<IMFPresentationDescriptor> presentation;
    bool announced = false;
public:
    HRESULT init(IMFAttributes* activation) {
        CHECK(initQueue());
        CHECK(activation->CopyAllItems(attrs.Get()));
        CHECK(SetGUID(MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID));
        stream.Attach(new (std::nothrow) MediaStream);
        if (!stream) return E_OUTOFMEMORY;
        CHECK(stream->init());
        ComPtr<IMFStreamDescriptor> d;
        CHECK(stream->GetStreamDescriptor(&d));
        IMFStreamDescriptor* descriptors[] = {d.Get()};
        CHECK(MFCreatePresentationDescriptor(1, descriptors, &presentation));
        CHECK(presentation->SelectStream(0));
        // Establish the back reference only after all fallible setup is complete.
        stream->attach(this);
        return S_OK;
    }
    STDMETHODIMP GetCharacteristics(DWORD* flags) override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        if (!flags) return E_POINTER;
        *flags = MFMEDIASOURCE_IS_LIVE | MFMEDIASOURCE_CAN_PAUSE;
        return S_OK;
    }
    STDMETHODIMP CreatePresentationDescriptor(IMFPresentationDescriptor** pd) override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        return pd ? presentation->Clone(pd) : E_POINTER;
    }
    STDMETHODIMP Start(IMFPresentationDescriptor* pd, const GUID* format, const PROPVARIANT* pos) override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        if (!pd || !pos) return E_POINTER;
        if (format && *format != GUID_NULL) return MF_E_UNSUPPORTED_TIME_FORMAT;
        ComPtr<IMFStreamDescriptor> d;
        BOOL selected = FALSE;
        DWORD id;
        CHECK(pd->GetStreamDescriptorByIndex(0, &selected, &d));
        CHECK(d->GetStreamIdentifier(&id));
        if (!selected || id != 0) return MF_E_INVALIDREQUEST;
        CHECK(stream->SetStreamState(MF_STREAM_STATE_RUNNING));
        CHECK(events->QueueEventParamUnk(announced ? MEUpdatedStream : MENewStream, GUID_NULL,
                                         S_OK, static_cast<IMFMediaStream*>(stream.Get())));
        announced = true;
        PROPVARIANT time{};
        time.vt = VT_I8;
        time.hVal.QuadPart = MFGetSystemTime();
        CHECK(stream->QueueEvent(MEStreamStarted, GUID_NULL, S_OK, &time));
        return QueueEvent(MESourceStarted, GUID_NULL, S_OK, &time);
    }
    STDMETHODIMP Stop() override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        CHECK(stream->SetStreamState(MF_STREAM_STATE_STOPPED));
        CHECK(stream->QueueEvent(MEStreamStopped, GUID_NULL, S_OK, nullptr));
        return QueueEvent(MESourceStopped, GUID_NULL, S_OK, nullptr);
    }
    STDMETHODIMP Pause() override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        MF_STREAM_STATE state;
        CHECK(stream->GetStreamState(&state));
        if (state != MF_STREAM_STATE_RUNNING) return MF_E_INVALID_STATE_TRANSITION;
        CHECK(stream->SetStreamState(MF_STREAM_STATE_PAUSED));
        CHECK(stream->QueueEvent(MEStreamPaused, GUID_NULL, S_OK, nullptr));
        return QueueEvent(MESourcePaused, GUID_NULL, S_OK, nullptr);
    }
    STDMETHODIMP Shutdown() override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        closed = true;
        stream->shutdown();
        return events->Shutdown();
    }
    STDMETHODIMP GetSourceAttributes(IMFAttributes** a) override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        return a ? attrs.CopyTo(a) : E_POINTER;
    }
    STDMETHODIMP GetStreamAttributes(DWORD id, IMFAttributes** a) override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        if (id) return MF_E_INVALIDSTREAMNUMBER;
        return a ? stream->attrs.CopyTo(a) : E_POINTER;
    }
    STDMETHODIMP GetAllocatorUsage(DWORD id, DWORD* input, MFSampleAllocatorUsage* usage) override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        if (id) return MF_E_INVALIDSTREAMNUMBER;
        if (!input || !usage) return E_POINTER;
        *input = 0;
        *usage = MFSampleAllocatorUsage_UsesCustomAllocator;
        return S_OK;
    }
    STDMETHODIMP SetDefaultAllocator(DWORD id, IUnknown*) override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        // Samples always use our own fixed-size system-memory 2D buffers.
        return id ? MF_E_INVALIDSTREAMNUMBER : S_OK;
    }
    STDMETHODIMP SetD3DManager(IUnknown*) override {
        std::lock_guard guard(lock);
        return closed ? MF_E_SHUTDOWN : S_OK;
    }
    STDMETHODIMP GetService(REFGUID, REFIID iid, void** p) override {
        std::lock_guard guard(lock);
        if (closed) return MF_E_SHUTDOWN;
        if (!p) return E_POINTER;
        *p = nullptr;
        if (iid == __uuidof(IMFMediaSourceEx) || iid == __uuidof(IKsControl)) return QueryInterface(iid,p);
        return MF_E_UNSUPPORTED_SERVICE;
    }
};

class Activator final : public Attributes<Object<IMFActivate>> {
    std::mutex lock;
    ComPtr<MediaSource> source;
public:
    STDMETHODIMP ActivateObject(REFIID id, void** p) override {
        if (!p) return E_POINTER;
        *p = nullptr;
        std::lock_guard guard(lock);
        if (!source) {
            ComPtr<MediaSource> s;
            s.Attach(new (std::nothrow) MediaSource);
            if (!s) return E_OUTOFMEMORY;
            CHECK(s->init(attrs.Get()));
            HRESULT hr = s->QueryInterface(id, p);
            if (FAILED(hr)) {
                s->Shutdown();
                return hr;
            }
            // The caller can release its activator while still using the source.
            source = s;
            return S_OK;
        }
        return source->QueryInterface(id, p);
    }
    STDMETHODIMP ShutdownObject() override {
        std::lock_guard guard(lock);
        if (source) source->Shutdown();
        source.Reset();
        return S_OK;
    }
    STDMETHODIMP DetachObject() override {
        std::lock_guard guard(lock);
        source.Reset();
        return S_OK;
    }
};

class ClassFactory final : public Object<IClassFactory> {
public:
    STDMETHODIMP CreateInstance(IUnknown* outer, REFIID id, void** p) override {
        if (!p) return E_POINTER;
        *p = nullptr;
        if (outer) return CLASS_E_NOAGGREGATION;
        ComPtr<Activator> a;
        a.Attach(new (std::nothrow) Activator);
        if (!a) return E_OUTOFMEMORY;
        CHECK(MFCreateAttributes(&a->attrs, 8));
        return a->QueryInterface(id, p);
    }
    STDMETHODIMP LockServer(BOOL hold) override {
        objects += hold ? 1 : -1;
        return S_OK;
    }
};
}

BOOL WINAPI DllMain(HINSTANCE h, DWORD reason, LPVOID) {
    if (reason == DLL_PROCESS_ATTACH) module = h;
    return TRUE;
}

STDAPI DllCanUnloadNow() { return objects == 0 ? S_OK : S_FALSE; }

STDAPI DllGetClassObject(REFCLSID cls, REFIID id, void** p) {
    if (!p) return E_POINTER;
    *p = nullptr;
    if (cls != CameraId) return CLASS_E_CLASSNOTAVAILABLE;
    ComPtr<ClassFactory> f;
    f.Attach(new (std::nothrow) ClassFactory);
    return f ? f->QueryInterface(id, p) : E_OUTOFMEMORY;
}

STDAPI DllRegisterServer() {
    wchar_t path[32768];
    DWORD len = GetModuleFileNameW(module, path, ARRAYSIZE(path));
    if (!len || len == ARRAYSIZE(path)) return HRESULT_FROM_WIN32(GetLastError());
    HKEY key;
    LONG rc = RegCreateKeyExW(HKEY_LOCAL_MACHINE, Key, 0, nullptr, 0, KEY_WRITE, nullptr, &key, nullptr);
    if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);
    constexpr wchar_t title[] = L"Zhichi Virtual Camera";
    constexpr wchar_t model[] = L"Both";
    rc = RegSetKeyValueW(key, nullptr, nullptr, REG_SZ, title, sizeof(title));
    if (!rc) rc = RegSetKeyValueW(key, L"InprocServer32", nullptr, REG_SZ, path, (len+1)*sizeof(wchar_t));
    if (!rc) rc = RegSetKeyValueW(key, L"InprocServer32", L"ThreadingModel", REG_SZ, model, sizeof(model));
    RegCloseKey(key);
    return HRESULT_FROM_WIN32(rc);
}

STDAPI DllUnregisterServer() {
    LONG rc = RegDeleteTreeW(HKEY_LOCAL_MACHINE, Key);
    return rc == ERROR_FILE_NOT_FOUND ? S_OK : HRESULT_FROM_WIN32(rc);
}
