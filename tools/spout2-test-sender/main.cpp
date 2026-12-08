// spout2-test-sender: D3D11 Spout2 test pattern sender.
//
// This tool is a manual/CI smoke test for the Spout2 SDK vendored under
// third_party/spout2. It sends a moving test pattern as a BGRA D3D11 texture.

#include <windows.h>

#include <d3d11.h>
#include <dxgi.h>
#include <objbase.h>

#include "SpoutDX.h"

#include <atomic>
#include <cerrno>
#include <chrono>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <thread>

namespace {

std::atomic<bool> g_stop{false};

BOOL WINAPI console_ctrl_handler(DWORD type)
{
    switch (type) {
    case CTRL_C_EVENT:
    case CTRL_BREAK_EVENT:
        g_stop.store(true, std::memory_order_relaxed);
        return TRUE;
    default:
        return FALSE;
    }
}

struct Options {
    std::string sender = "VRCSender1";
    unsigned width = 1920;
    unsigned height = 1080;
    unsigned fps = 60;
    unsigned seconds = 0; // 0 = run until Ctrl+C
    bool check = false;
};

enum class ParseResult {
    Ok,
    Help,
    Error,
};

void print_usage(const char* program)
{
    std::printf(
        "Usage: %s [options]\n"
        "\n"
        "Sends a moving BGRA test pattern through a D3D11 Spout2 sender.\n"
        "\n"
        "Options:\n"
        "  --sender <name>   Spout sender name (default: VRCSender1)\n"
        "  --width <px>      Frame width (default: 1920)\n"
        "  --height <px>     Frame height (default: 1080)\n"
        "  --fps <n>         Frames per second (default: 60)\n"
        "  --seconds <n>     Run time in seconds; 0 = forever (default: 0)\n"
        "  --check           Create the device/sender, validate LUID/shared handle, exit\n"
        "  --help            Show this help\n"
        "\n"
        "Exit codes: 0 success, 1 runtime failure, 2 invalid arguments.\n",
        program);
}

bool parse_unsigned(const char* text, unsigned long minimum, unsigned long maximum, unsigned long& value)
{
    if (!text || !text[0])
        return false;

    errno = 0;
    char* end = nullptr;
    const unsigned long parsed = std::strtoul(text, &end, 10);
    if (errno != 0 || end == text || *end != '\0' || parsed < minimum || parsed > maximum)
        return false;

    value = parsed;
    return true;
}

ParseResult parse_args(int argc, char** argv, Options& options)
{
    for (int i = 1; i < argc; ++i) {
        std::string arg = argv[i];
        std::string inline_value;
        bool has_inline_value = false;

        const std::string::size_type equals = arg.find('=');
        if (equals != std::string::npos) {
            inline_value = arg.substr(equals + 1);
            arg.erase(equals);
            has_inline_value = true;
        }

        auto require_value = [&](std::string& value) -> bool {
            if (has_inline_value) {
                value = inline_value;
                return true;
            }
            if (i + 1 >= argc)
                return false;
            value = argv[++i];
            return true;
        };

        if (arg == "--help" || arg == "-h") {
            if (has_inline_value)
                return ParseResult::Error;
            print_usage(argv[0]);
            return ParseResult::Help;
        }

        if (arg == "--check") {
            if (has_inline_value)
                return ParseResult::Error;
            options.check = true;
            continue;
        }

        std::string value;
        if (arg == "--sender" || arg == "--width" || arg == "--height" || arg == "--fps" ||
            arg == "--seconds") {
            if (!require_value(value)) {
                std::fprintf(stderr, "[spout2-test-sender] missing value for %s\n", arg.c_str());
                return ParseResult::Error;
            }
        } else {
            std::fprintf(stderr, "[spout2-test-sender] unknown option: %s\n", arg.c_str());
            return ParseResult::Error;
        }

        unsigned long parsed = 0;
        if (arg == "--sender") {
            if (value.empty() || value.size() >= 256) {
                std::fprintf(stderr, "[spout2-test-sender] invalid sender name\n");
                return ParseResult::Error;
            }
            options.sender = value;
        } else if (arg == "--width") {
            if (!parse_unsigned(value.c_str(), 16, 8192, parsed)) {
                std::fprintf(stderr, "[spout2-test-sender] invalid width: %s\n", value.c_str());
                return ParseResult::Error;
            }
            options.width = static_cast<unsigned>(parsed);
        } else if (arg == "--height") {
            if (!parse_unsigned(value.c_str(), 16, 8192, parsed)) {
                std::fprintf(stderr, "[spout2-test-sender] invalid height: %s\n", value.c_str());
                return ParseResult::Error;
            }
            options.height = static_cast<unsigned>(parsed);
        } else if (arg == "--fps") {
            if (!parse_unsigned(value.c_str(), 1, 240, parsed)) {
                std::fprintf(stderr, "[spout2-test-sender] invalid fps: %s\n", value.c_str());
                return ParseResult::Error;
            }
            options.fps = static_cast<unsigned>(parsed);
        } else if (arg == "--seconds") {
            if (!parse_unsigned(value.c_str(), 0, 86400, parsed)) {
                std::fprintf(stderr, "[spout2-test-sender] invalid seconds: %s\n", value.c_str());
                return ParseResult::Error;
            }
            options.seconds = static_cast<unsigned>(parsed);
        }
    }

    return ParseResult::Ok;
}

struct D3D11Context {
    ID3D11Device* device = nullptr;
    ID3D11DeviceContext* context = nullptr;
    D3D_DRIVER_TYPE driver_type = D3D_DRIVER_TYPE_HARDWARE;
    D3D_FEATURE_LEVEL feature_level = D3D_FEATURE_LEVEL_10_0;

    ~D3D11Context()
    {
        if (context)
            context->Release();
        if (device)
            device->Release();
    }
};

const char* driver_type_name(D3D_DRIVER_TYPE type)
{
    switch (type) {
    case D3D_DRIVER_TYPE_HARDWARE:
        return "hardware";
    case D3D_DRIVER_TYPE_WARP:
        return "WARP (software)";
    case D3D_DRIVER_TYPE_REFERENCE:
        return "reference";
    default:
        return "unknown";
    }
}

const char* feature_level_name(D3D_FEATURE_LEVEL level)
{
    switch (level) {
    case D3D_FEATURE_LEVEL_11_1:
        return "11_1";
    case D3D_FEATURE_LEVEL_11_0:
        return "11_0";
    case D3D_FEATURE_LEVEL_10_1:
        return "10_1";
    case D3D_FEATURE_LEVEL_10_0:
        return "10_0";
    default:
        return "unknown";
    }
}

bool create_device(D3D11Context& context)
{
    const D3D_FEATURE_LEVEL feature_levels[] = {
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    };
    const UINT flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;

    HRESULT hr = D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr, flags, feature_levels,
        static_cast<UINT>(sizeof(feature_levels) / sizeof(feature_levels[0])), D3D11_SDK_VERSION,
        &context.device, &context.feature_level, &context.context);
    context.driver_type = D3D_DRIVER_TYPE_HARDWARE;

    if (FAILED(hr)) {
        std::fprintf(stderr,
            "[spout2-test-sender] hardware D3D11 device unavailable (0x%08lX); trying WARP\n",
            static_cast<unsigned long>(hr));
        context.device = nullptr;
        context.context = nullptr;
        context.feature_level = D3D_FEATURE_LEVEL_10_0;
        hr = D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_WARP, nullptr, flags, feature_levels,
            static_cast<UINT>(sizeof(feature_levels) / sizeof(feature_levels[0])), D3D11_SDK_VERSION,
            &context.device, &context.feature_level, &context.context);
        context.driver_type = D3D_DRIVER_TYPE_WARP;
    }

    if (FAILED(hr) || !context.device || !context.context) {
        std::fprintf(stderr, "[spout2-test-sender] D3D11CreateDevice failed: 0x%08lX\n",
            static_cast<unsigned long>(hr));
        return false;
    }

    std::printf("[spout2-test-sender] D3D11 device: %s, feature level %s\n",
        driver_type_name(context.driver_type), feature_level_name(context.feature_level));
    return true;
}

bool print_adapter_info(ID3D11Device* device)
{
    IDXGIDevice* dxgi_device = nullptr;
    if (FAILED(device->QueryInterface(IID_PPV_ARGS(&dxgi_device))) || !dxgi_device) {
        std::fprintf(stderr, "[spout2-test-sender] could not query IDXGIDevice; adapter LUID unavailable\n");
        return false;
    }

    IDXGIAdapter* adapter = nullptr;
    if (FAILED(dxgi_device->GetAdapter(&adapter)) || !adapter) {
        std::fprintf(stderr, "[spout2-test-sender] could not query DXGI adapter; adapter LUID unavailable\n");
        dxgi_device->Release();
        return false;
    }

    bool ok = false;
    DXGI_ADAPTER_DESC desc{};
    if (SUCCEEDED(adapter->GetDesc(&desc))) {
        char name[256] = {};
        WideCharToMultiByte(CP_UTF8, 0, desc.Description, -1, name, static_cast<int>(sizeof(name)),
            nullptr, nullptr);
        const unsigned long luid_high = static_cast<unsigned long>(desc.AdapterLuid.HighPart);
        const unsigned long luid_low = static_cast<unsigned long>(desc.AdapterLuid.LowPart);
        std::printf("[spout2-test-sender] adapter: %s\n", name);
        std::printf("[spout2-test-sender] adapter LUID: 0x%08lX%08lX (high=0x%08lX low=0x%08lX)\n",
            luid_high, luid_low, luid_high, luid_low);
        std::printf("[spout2-test-sender] adapter vendor=0x%04X device=0x%04X\n",
            desc.VendorId, desc.DeviceId);
        ok = true;
    } else {
        std::fprintf(stderr, "[spout2-test-sender] could not read DXGI adapter description; "
            "adapter LUID unavailable\n");
    }

    adapter->Release();
    dxgi_device->Release();
    return ok;
}

bool probe_shared_texture(ID3D11Device* device, unsigned width, unsigned height)
{
    // SpoutDX creates a legacy D3D11 shared texture with these flags. Probe the
    // same combination first so a WARP/software adapter fails cleanly instead
    // of reaching SpoutDX's unchecked CreateSharedDX11Texture failure path.
    D3D11_TEXTURE2D_DESC desc{};
    desc.Width = width;
    desc.Height = height;
    desc.MipLevels = 1;
    desc.ArraySize = 1;
    desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    desc.SampleDesc.Count = 1;
    desc.Usage = D3D11_USAGE_DEFAULT;
    desc.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
    desc.MiscFlags = D3D11_RESOURCE_MISC_SHARED;

    ID3D11Texture2D* texture = nullptr;
    const HRESULT create_result = device->CreateTexture2D(&desc, nullptr, &texture);
    if (FAILED(create_result) || !texture) {
        std::fprintf(stderr,
            "[spout2-test-sender] shared %ux%u BGRA texture creation failed: 0x%08lX; this "
            "adapter (often WARP) cannot act as a Spout sender\n",
            width, height, static_cast<unsigned long>(create_result));
        return false;
    }

    IDXGIResource* resource = nullptr;
    HRESULT hr = texture->QueryInterface(IID_PPV_ARGS(&resource));
    HANDLE shared_handle = nullptr;
    if (SUCCEEDED(hr) && resource)
        hr = resource->GetSharedHandle(&shared_handle);

    if (resource)
        resource->Release();
    texture->Release();

    if (FAILED(hr) || !shared_handle) {
        std::fprintf(stderr,
            "[spout2-test-sender] shared texture has no usable share handle: 0x%08lX; this "
            "adapter (often WARP) cannot act as a Spout sender\n",
            static_cast<unsigned long>(hr));
        return false;
    }

    return true;
}

bool create_pattern_texture(ID3D11Device* device, unsigned width, unsigned height,
    ID3D11Texture2D** texture)
{
    D3D11_TEXTURE2D_DESC desc{};
    desc.Width = width;
    desc.Height = height;
    desc.MipLevels = 1;
    desc.ArraySize = 1;
    desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    desc.SampleDesc.Count = 1;
    desc.SampleDesc.Quality = 0;
    desc.Usage = D3D11_USAGE_DYNAMIC;
    desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_WRITE;

    const HRESULT hr = device->CreateTexture2D(&desc, nullptr, texture);
    if (FAILED(hr)) {
        std::fprintf(stderr,
            "[spout2-test-sender] CreateTexture2D(%ux%u BGRA) failed: 0x%08lX\n", width, height,
            static_cast<unsigned long>(hr));
        return false;
    }

    return true;
}

bool render_pattern(ID3D11DeviceContext* context, ID3D11Texture2D* texture, unsigned width,
    unsigned height, std::uint64_t frame)
{
    D3D11_MAPPED_SUBRESOURCE mapped{};
    const HRESULT hr = context->Map(texture, 0, D3D11_MAP_WRITE_DISCARD, 0, &mapped);
    if (FAILED(hr)) {
        std::fprintf(stderr, "[spout2-test-sender] Map failed: 0x%08lX\n",
            static_cast<unsigned long>(hr));
        return false;
    }

    const unsigned bar_width = (width / 12) > 8 ? (width / 12) : 8;
    const unsigned travel = width + bar_width;
    const unsigned step = (width / 120) > 4 ? (width / 120) : 4;
    const int bar_x = static_cast<int>(((frame * step) + (width / 4)) % travel) -
        static_cast<int>(bar_width);
    const int second_bar_x = static_cast<int>(((frame * step * 2) + (width / 2)) % travel) -
        static_cast<int>(bar_width / 3);

    auto* base = static_cast<std::uint8_t*>(mapped.pData);
    for (unsigned y = 0; y < height; ++y) {
        auto* row = reinterpret_cast<std::uint32_t*>(base + static_cast<std::size_t>(y) * mapped.RowPitch);
        const unsigned green = (y * 191) / height;
        for (unsigned x = 0; x < width; ++x) {
            unsigned red = (x * 255) / width;
            unsigned blue = 48 + ((x + y) & 0x3F);
            unsigned value_green = green;

            if (static_cast<int>(x) >= bar_x && static_cast<int>(x) < bar_x + static_cast<int>(bar_width)) {
                red = value_green = blue = 255;
            } else if (static_cast<int>(x) >= second_bar_x &&
                static_cast<int>(x) < second_bar_x + static_cast<int>(bar_width / 3)) {
                red = 255;
                value_green = 128;
                blue = 0;
            }

            // DXGI_FORMAT_B8G8R8A8_UNORM: memory bytes are B, G, R, A.
            row[x] = (0xFFu << 24) | ((red & 0xFFu) << 16) | ((value_green & 0xFFu) << 8) |
                (blue & 0xFFu);
        }
    }

    context->Unmap(texture, 0);
    return true;
}

class SpoutSender {
public:
    ~SpoutSender()
    {
        dx.ReleaseSender();
        dx.CloseDirectX11();
    }

    bool open(ID3D11Device* device, const std::string& name)
    {
        dx.SetSenderName(name.c_str());
        dx.SetSenderFormat(DXGI_FORMAT_B8G8R8A8_UNORM);
        if (!dx.OpenDirectX11(device)) {
            std::fprintf(stderr, "[spout2-test-sender] OpenDirectX11 failed\n");
            return false;
        }
        return true;
    }

    const char* name() { return dx.GetName(); }
    bool send(ID3D11Texture2D* texture) { return dx.SendTexture(texture); }
    bool initialized() { return dx.IsInitialized(); }
    HANDLE share_handle() { return dx.GetSenderHandle(); }

private:
    spoutDX dx;
};

bool send_frame(ID3D11DeviceContext* context, SpoutSender& sender, ID3D11Texture2D* texture,
    unsigned width, unsigned height, std::uint64_t frame)
{
    if (!render_pattern(context, texture, width, height, frame))
        return false;

    if (!sender.send(texture)) {
        std::fprintf(stderr, "[spout2-test-sender] SendTexture failed\n");
        return false;
    }

    if (!sender.initialized()) {
        std::fprintf(stderr,
            "[spout2-test-sender] Spout sender did not initialize; shared texture creation may be "
            "unsupported by this adapter (WARP)\n");
        return false;
    }

    if (!sender.share_handle()) {
        std::fprintf(stderr,
            "[spout2-test-sender] Spout sender has no share handle; SendTexture did not create a "
            "usable shared texture\n");
        return false;
    }

    return true;
}

int run_sender(const Options& options, D3D11Context& context, bool adapter_luid_ok)
{
    if (!probe_shared_texture(context.device, options.width, options.height))
        return 1;

    SpoutSender sender;
    if (!sender.open(context.device, options.sender))
        return 1;

    ID3D11Texture2D* texture = nullptr;
    if (!create_pattern_texture(context.device, options.width, options.height, &texture))
        return 1;

    int exit_code = 0;
    if (options.check) {
        std::printf("[spout2-test-sender] check: sending one %ux%u BGRA frame as '%s'\n",
            options.width, options.height, sender.name());
        const bool sent = send_frame(context.context, sender, texture, options.width, options.height, 0);
        if (!adapter_luid_ok) {
            std::fprintf(stderr,
                "[spout2-test-sender] check: adapter LUID unavailable; --check requires a usable "
                "DXGI adapter LUID\n");
        }
        if (sent && adapter_luid_ok) {
            std::printf("[spout2-test-sender] check: OK\n");
        } else {
            std::printf("[spout2-test-sender] check: FAILED\n");
            exit_code = 1;
        }
    } else {
        SetConsoleCtrlHandler(console_ctrl_handler, TRUE);

        const auto start = std::chrono::steady_clock::now();
        const auto duration = std::chrono::duration<double>(options.seconds);
        const auto frame_interval =
            std::chrono::duration<double>(1.0 / static_cast<double>(options.fps));
        auto next_frame = start;
        std::uint64_t frame = 0;
        auto last_report = start;
        bool failed = false;

        std::printf("[spout2-test-sender] sending %ux%u BGRA at %u fps as '%s' for %s\n",
            options.width, options.height, options.fps, sender.name(),
            options.seconds == 0 ? "until Ctrl+C" : "a fixed duration");

        while (!g_stop.load(std::memory_order_relaxed)) {
            const auto now = std::chrono::steady_clock::now();
            if (options.seconds != 0 && (now - start) >= duration)
                break;

            if (!send_frame(context.context, sender, texture, options.width, options.height, frame)) {
                failed = true;
                break;
            }

            ++frame;
            next_frame += std::chrono::duration_cast<std::chrono::steady_clock::duration>(
                frame_interval);

            const auto after = std::chrono::steady_clock::now();
            if (next_frame > after) {
                std::this_thread::sleep_until(next_frame);
            } else if ((after - next_frame) > std::chrono::seconds(2)) {
                // Do not try to catch up after a long stall.
                next_frame = after;
            }

            if ((after - last_report) >= std::chrono::seconds(2)) {
                std::printf("[spout2-test-sender] frames sent: %llu\n",
                    static_cast<unsigned long long>(frame));
                last_report = after;
            }
        }

        if (g_stop.load(std::memory_order_relaxed))
            std::printf("[spout2-test-sender] stopped by Ctrl+C\n");

        if (failed) {
            exit_code = 1;
        } else {
            std::printf("[spout2-test-sender] sent %llu frame(s)\n",
                static_cast<unsigned long long>(frame));
        }

        SetConsoleCtrlHandler(console_ctrl_handler, FALSE);
    }

    texture->Release();
    return exit_code;
}

} // namespace

int main(int argc, char** argv)
{
    Options options;
    const ParseResult parsed = parse_args(argc, argv, options);
    if (parsed == ParseResult::Help)
        return 0;
    if (parsed == ParseResult::Error) {
        print_usage(argv[0]);
        return 2;
    }

    const HRESULT com_result = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    const bool com_initialized = SUCCEEDED(com_result);

    int exit_code = 0;
    {
        D3D11Context context;
        if (!create_device(context)) {
            exit_code = 1;
        } else {
            const bool adapter_luid_ok = print_adapter_info(context.device);
            exit_code = run_sender(options, context, adapter_luid_ok);
        }
    }

    if (com_initialized)
        CoUninitialize();

    return exit_code;
}
