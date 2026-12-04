import AuthenticationServices
import CryptoKit
import Foundation
import Security

struct DriveStatus: Encodable {
    let configured: Bool
    let connected: Bool
    let needsReconnect: Bool
    var personalScope = false

    enum CodingKeys: String, CodingKey {
        case configured, connected
        case needsReconnect = "needs_reconnect"
        case personalScope = "personal_scope"
    }
}

struct DriveToken: Encodable {
    let token: String
}

@MainActor
final class GoogleDriveOAuth {
    private static let scope = "https://www.googleapis.com/auth/drive"
    private static let personalScope = "https://www.googleapis.com/auth/drive.appdata"
    private static let callbackPath = "/oauth2callback"
    private static let tokenEndpoint = URL(string: "https://oauth2.googleapis.com/token")!
    private static let revokeEndpoint = URL(string: "https://oauth2.googleapis.com/revoke")!

    private let client = OAuthClient(bundle: .main)
    private let network: URLSession = {
        let config = URLSessionConfiguration.ephemeral
        config.timeoutIntervalForRequest = 20
        config.timeoutIntervalForResource = 30
        return URLSession(configuration: config)
    }()
    private var cachedToken: AccessToken?
    private var refresh: Task<AccessToken, Error>?
    private var changingConnection = false

    func status() throws -> DriveStatus {
        guard let client else {
            return DriveStatus(configured: false, connected: false, needsReconnect: false)
        }
        let credential = try client.keychain.read()
        let connected = Self.hasScope(Self.scope, in: credential?.scope)
        return DriveStatus(configured: true, connected: connected, needsReconnect: credential != nil && !connected,
                           personalScope: connected && Self.hasScope(Self.personalScope, in: credential?.scope))
    }

    func connect(presentationWindow: () -> ASPresentationAnchor?) async throws -> DriveStatus {
        guard let client else { return try status() }
        try beginConnectionChange()
        defer { changingConnection = false }
        let current = try status()
        if current.connected && current.personalScope {
            return current
        }
        guard let window = presentationWindow() else {
            throw DriveOAuthError("Откройте FEOMS, чтобы подключить Google Drive.")
        }

        let state = try randomString()
        let verifier = try randomString()
        let challenge = base64URL(Data(SHA256.hash(data: Data(verifier.utf8))))
        let redirect = "\(client.scheme):\(Self.callbackPath)"
        var authorization = URLComponents(string: "https://accounts.google.com/o/oauth2/v2/auth")!
        authorization.queryItems = [
            URLQueryItem(name: "client_id", value: client.id),
            URLQueryItem(name: "redirect_uri", value: redirect),
            URLQueryItem(name: "response_type", value: "code"),
            URLQueryItem(name: "scope", value: "\(Self.scope) \(Self.personalScope)"),
            URLQueryItem(name: "access_type", value: "offline"),
            URLQueryItem(name: "prompt", value: "consent"),
            URLQueryItem(name: "state", value: state),
            URLQueryItem(name: "code_challenge", value: challenge),
            URLQueryItem(name: "code_challenge_method", value: "S256"),
        ]
        let callback = try await authenticate(
            at: authorization.url!, scheme: client.scheme, window: window
        )
        let code = try authorizationCode(from: callback, scheme: client.scheme, state: state)
        let response = try await exchange([
            "client_id": client.id,
            "grant_type": "authorization_code",
            "code": code,
            "redirect_uri": redirect,
            "code_verifier": verifier,
        ], requireScope: true)
        guard let refreshToken = response.refreshToken, !refreshToken.isEmpty else {
            throw DriveOAuthError("Google Drive не выдал токен для повторного доступа.")
        }
        try client.keychain.write(StoredCredential(refreshToken: refreshToken, scope: response.scope))
        cachedToken = response.access
        return try status()
    }

    func disconnect() async throws -> DriveStatus {
        guard let client else { return try status() }
        try beginConnectionChange()
        defer { changingConnection = false }
        await invalidate()

        if let credential = try client.keychain.read() {
            let (data, status) = try await post(Self.revokeEndpoint, ["token": credential.refreshToken])
            let error = googleError(in: data)
            guard (200..<300).contains(status) || (status == 400 && error == "invalid_token") else {
                throw DriveOAuthError("Не удалось отозвать доступ к Google Drive (HTTP \(status)).")
            }
            try client.keychain.delete()
        }
        return DriveStatus(configured: true, connected: false, needsReconnect: false)
    }

    func token() async throws -> DriveToken {
        guard let client else { throw DriveOAuthError("Google Drive на iOS не настроен.") }
        guard !changingConnection else { throw connectionBusy }
        guard let credential = try client.keychain.read() else {
            throw DriveOAuthError("Подключите Google Drive.")
        }
        guard Self.hasScope(Self.scope, in: credential.scope) else {
            cachedToken = nil
            throw TokenExchangeError.missingScope
        }
        if let cachedToken, cachedToken.expiresAt.timeIntervalSinceNow > 60 {
            return DriveToken(token: cachedToken.value)
        }
        if let refresh {
            let access = try await refresh.value
            return DriveToken(token: access.value)
        }
        let task = Task {
            defer { refresh = nil }
            do {
                let response = try await exchange([
                    "client_id": client.id,
                    "grant_type": "refresh_token",
                    "refresh_token": credential.refreshToken,
                ], requireScope: false)
                let replacement = response.refreshToken.flatMap { $0.isEmpty ? nil : $0 } ?? credential.refreshToken
                let scopes = response.scope ?? credential.scope
                if replacement != credential.refreshToken || scopes != credential.scope {
                    try client.keychain.write(StoredCredential(refreshToken: replacement, scope: scopes))
                }
                let access = response.access
                cachedToken = access
                return access
            } catch let error as TokenExchangeError {
                cachedToken = nil
                switch error {
                case .invalidGrant:
                    try client.keychain.delete()
                case .missingScope:
                    try client.keychain.write(StoredCredential(refreshToken: credential.refreshToken, scope: nil))
                }
                throw error
            }
        }
        refresh = task
        let access = try await task.value
        return DriveToken(token: access.value)
    }

    private static func hasScope(_ scope: String, in scopes: String?) -> Bool {
        scopes?.split(whereSeparator: \.isWhitespace).contains(Substring(scope)) ?? false
    }

    func invalidate() async {
        if let refresh {
            _ = await refresh.result
        }
        cachedToken = nil
    }

    private var connectionBusy: DriveOAuthError {
        DriveOAuthError("Дождитесь завершения подключения или отключения Google Drive.")
    }

    private func beginConnectionChange() throws {
        guard !changingConnection else { throw connectionBusy }
        changingConnection = true
    }

    private func authenticate(
        at url: URL, scheme: String, window: ASPresentationAnchor
    ) async throws -> URL {
        let context = PresentationContext(window: window)
        defer { withExtendedLifetime(context) {} }
        return try await withCheckedThrowingContinuation { continuation in
            let completed: ASWebAuthenticationSession.CompletionHandler = { callback, error in
                if let callback {
                    continuation.resume(returning: callback)
                } else if (error as? ASWebAuthenticationSessionError)?.code == .canceledLogin {
                    continuation.resume(throwing: DriveOAuthError("Подключение Google Drive отменено."))
                } else {
                    continuation.resume(throwing: DriveOAuthError("Не удалось открыть вход в Google Drive."))
                }
            }
            let session: ASWebAuthenticationSession
            if #available(iOS 17.4, *) {
                session = ASWebAuthenticationSession(url: url, callback: .customScheme(scheme), completionHandler: completed)
            } else {
                session = ASWebAuthenticationSession(url: url, callbackURLScheme: scheme, completionHandler: completed)
            }
            session.presentationContextProvider = context
            if !session.start() {
                continuation.resume(throwing: DriveOAuthError("Не удалось начать вход в Google Drive."))
            }
        }
    }

    private func authorizationCode(from url: URL, scheme: String, state: String) throws -> String {
        guard let callback = URLComponents(url: url, resolvingAgainstBaseURL: false),
            callback.scheme == scheme, callback.host == nil, callback.path == Self.callbackPath,
            let query = callback.queryItems,
            query.filter({ $0.name == "state" }).map(\.value) == [state]
        else {
            throw DriveOAuthError("Google Drive вернул неверный ответ авторизации.")
        }
        guard !query.contains(where: { $0.name == "error" }) else {
            throw DriveOAuthError("Доступ к Google Drive не предоставлен.")
        }
        let codes = query.filter { $0.name == "code" }
        guard codes.count == 1, let code = codes.first?.value, !code.isEmpty else {
            throw DriveOAuthError("Google Drive не вернул код авторизации.")
        }
        return code
    }

    private func exchange(
        _ parameters: [String: String], requireScope: Bool
    ) async throws -> TokenResponse {
        let (data, status) = try await post(Self.tokenEndpoint, parameters)
        guard (200..<300).contains(status) else {
            if googleError(in: data) == "invalid_grant",
                parameters["grant_type"] == "refresh_token"
            {
                throw TokenExchangeError.invalidGrant
            }
            throw DriveOAuthError("Не удалось получить токен Google Drive (HTTP \(status)).")
        }
        guard let response = try? JSONDecoder().decode(TokenResponse.self, from: data) else {
            throw DriveOAuthError("Google Drive вернул неверный токен.")
        }
        let hasRequiredScope = response.scope.map { scopes in
            scopes.split(whereSeparator: \.isWhitespace).contains(Substring(Self.scope))
        } ?? !requireScope
        guard hasRequiredScope else { throw TokenExchangeError.missingScope }
        guard !response.accessToken.isEmpty, response.expiresIn > 0,
            response.tokenType.caseInsensitiveCompare("Bearer") == .orderedSame
        else {
            throw DriveOAuthError("Google Drive вернул неверный токен.")
        }
        return response
    }

    private func post(
        _ url: URL, _ parameters: [String: String]
    ) async throws -> (Data, Int) {
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
        let allowed = CharacterSet(charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~")
        request.httpBody = Data(parameters.map { key, value in
            "\(key)=\(value.addingPercentEncoding(withAllowedCharacters: allowed)!)"
        }.joined(separator: "&").utf8)

        let response: (Data, URLResponse)
        do {
            response = try await network.data(for: request)
        } catch {
            throw DriveOAuthError("Не удалось связаться с Google Drive. Проверьте соединение.")
        }
        guard let http = response.1 as? HTTPURLResponse else {
            throw DriveOAuthError("Google Drive вернул неверный сетевой ответ.")
        }
        return (response.0, http.statusCode)
    }

    private func googleError(in data: Data) -> String? {
        struct ErrorResponse: Decodable { let error: String }
        return (try? JSONDecoder().decode(ErrorResponse.self, from: data))?.error
    }

    private func randomString() throws -> String {
        var bytes = [UInt8](repeating: 0, count: 32)
        let status = bytes.withUnsafeMutableBytes { buffer in
            SecRandomCopyBytes(kSecRandomDefault, buffer.count, buffer.baseAddress!)
        }
        guard status == errSecSuccess else {
            throw DriveOAuthError("Не удалось подготовить защищённый вход в Google Drive.")
        }
        return base64URL(Data(bytes))
    }

    private func base64URL(_ data: Data) -> String {
        data.base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }
}

private final class PresentationContext: NSObject, ASWebAuthenticationPresentationContextProviding {
    let window: ASPresentationAnchor

    init(window: ASPresentationAnchor) {
        self.window = window
    }

    func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor {
        window
    }
}

private struct AccessToken {
    let value: String
    let expiresAt: Date
}

private struct TokenResponse: Decodable {
    let accessToken: String
    let refreshToken: String?
    let expiresIn: TimeInterval
    let tokenType: String
    let scope: String?

    var access: AccessToken {
        AccessToken(value: accessToken, expiresAt: Date().addingTimeInterval(expiresIn))
    }

    enum CodingKeys: String, CodingKey {
        case accessToken = "access_token"
        case refreshToken = "refresh_token"
        case expiresIn = "expires_in"
        case tokenType = "token_type"
        case scope
    }
}

private enum TokenExchangeError: LocalizedError {
    case invalidGrant
    case missingScope

    var errorDescription: String? {
        switch self {
        case .invalidGrant:
            return "Доступ к Google Drive истёк. Подключите его снова."
        case .missingScope:
            return "Переподключите Google Диск в FEOMS, чтобы разрешить полный доступ к файлам."
        }
    }
}

struct DriveOAuthError: LocalizedError {
    let errorDescription: String?

    init(_ message: String) {
        errorDescription = message
    }
}

private struct OAuthClient {
    let id: String
    let scheme: String
    let keychain: DriveKeychain

    init?(bundle: Bundle) {
        guard let id = bundle.object(forInfoDictionaryKey: "FEOMSGoogleIOSClientID") as? String,
            id.range(of: #"^[0-9]+-[a-z0-9]+\.apps\.googleusercontent\.com$"#,
                     options: .regularExpression) != nil,
            let urlTypes = bundle.object(forInfoDictionaryKey: "CFBundleURLTypes") as? [[String: Any]]
        else { return nil }
        let scheme = id.split(separator: ".").reversed().joined(separator: ".")
        guard urlTypes.contains(where: { ($0["CFBundleURLSchemes"] as? [String])?.contains(scheme) == true })
        else { return nil }
        self.id = id
        self.scheme = scheme
        self.keychain = DriveKeychain(clientID: id)
    }
}
