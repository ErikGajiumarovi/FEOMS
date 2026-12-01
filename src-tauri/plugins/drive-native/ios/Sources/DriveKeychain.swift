import Foundation
import Security

struct StoredCredential: Codable {
    let refreshToken: String
    let scope: String?
}

struct DriveKeychain {
    let clientID: String

    private var query: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: "app.feoms.player.google-drive",
            kSecAttrAccount as String: clientID,
        ]
    }

    func read() throws -> StoredCredential? {
        var lookup = query
        lookup[kSecReturnData as String] = true
        lookup[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(lookup as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        try check(status)
        let invalidCredential = DriveOAuthError("Не удалось прочитать сохранённый доступ к Google Drive.")
        guard let data = result as? Data, let raw = String(data: data, encoding: .utf8), !raw.isEmpty else {
            throw invalidCredential
        }
        if !raw.hasPrefix("{") {
            return StoredCredential(refreshToken: raw, scope: nil)
        }
        guard let credential = try? JSONDecoder().decode(StoredCredential.self, from: data),
            !credential.refreshToken.isEmpty
        else { throw invalidCredential }
        return credential
    }

    func write(_ credential: StoredCredential) throws {
        let data = try JSONEncoder().encode(credential)
        var item = query
        item[kSecValueData as String] = data
        item[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        let status = SecItemAdd(item as CFDictionary, nil)
        if status == errSecDuplicateItem {
            let update = [kSecValueData as String: data]
            try check(SecItemUpdate(query as CFDictionary, update as CFDictionary))
        } else {
            try check(status)
        }
    }

    func delete() throws {
        let status = SecItemDelete(query as CFDictionary)
        if status != errSecItemNotFound { try check(status) }
    }

    private func check(_ status: OSStatus) throws {
        guard status == errSecSuccess else {
            throw DriveOAuthError("Не удалось получить доступ к Keychain (\(status)).")
        }
    }
}
