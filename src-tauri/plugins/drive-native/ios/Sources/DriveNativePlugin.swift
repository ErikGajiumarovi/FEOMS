import AuthenticationServices
import Tauri
import UIKit
import WebKit

final class DriveNativePlugin: Plugin {
    private weak var webView: WKWebView?
    @MainActor private lazy var drive = GoogleDriveOAuth()

    override func load(webview: WKWebView) {
        webView = webview
    }

    @objc func status(_ invoke: Invoke) {
        respond(to: invoke) { try self.drive.status() }
    }

    @objc func connect(_ invoke: Invoke) {
        respond(to: invoke) {
            try await self.drive.connect {
                // Calls from Rust can be non-contextual. Use the plugin's own webview
                // when Tauri has no presenting controller for that call.
                invoke.presentingViewController()?.viewIfLoaded?.window
                    ?? (invoke.isContextual ? nil : self.webView?.window)
            }
        }
    }

    @objc func disconnect(_ invoke: Invoke) {
        respond(to: invoke) { try await self.drive.disconnect() }
    }

    @objc func token(_ invoke: Invoke) {
        respond(to: invoke) { try await self.drive.token() }
    }

    @objc func invalidate(_ invoke: Invoke) {
        respond(to: invoke) {
            await self.drive.invalidate()
            return EmptyResponse()
        }
    }

    private func respond<Response: Encodable>(
        to invoke: Invoke,
        _ action: @escaping @MainActor () async throws -> Response
    ) {
        Task { @MainActor in
            do {
                let response = try await action()
                invoke.resolve(response)
            } catch {
                invoke.reject(error.localizedDescription)
            }
        }
    }
}

private struct EmptyResponse: Encodable {}

@_cdecl("init_plugin_drive_native")
public func initPluginDriveNative() -> Plugin {
    DriveNativePlugin()
}
