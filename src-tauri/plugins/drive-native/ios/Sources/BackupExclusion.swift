import Foundation

@_cdecl("feoms_exclude_from_backup")
public func excludeFromBackup(_ filePath: UnsafePointer<CChar>) -> Bool {
    guard let path = String(validatingUTF8: filePath) else { return false }
    var url = URL(fileURLWithPath: path)
    var values = URLResourceValues()
    values.isExcludedFromBackup = true
    do {
        try url.setResourceValues(values)
        return true
    } catch {
        return false
    }
}
