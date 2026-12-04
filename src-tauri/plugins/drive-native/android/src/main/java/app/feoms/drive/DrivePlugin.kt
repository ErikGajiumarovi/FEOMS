package app.feoms.drive

import android.app.Activity
import android.content.Context
import androidx.activity.result.ActivityResult
import androidx.activity.result.IntentSenderRequest
import androidx.appcompat.app.AppCompatActivity
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import com.google.android.gms.auth.api.identity.AuthorizationRequest
import com.google.android.gms.auth.api.identity.AuthorizationResult
import com.google.android.gms.auth.api.identity.ClearTokenRequest
import com.google.android.gms.auth.api.identity.Identity
import com.google.android.gms.auth.api.identity.RevokeAccessRequest
import com.google.android.gms.common.ConnectionResult
import com.google.android.gms.common.GoogleApiAvailability
import com.google.android.gms.common.api.ApiException
import com.google.android.gms.common.api.CommonStatusCodes
import com.google.android.gms.common.api.Scope
import com.google.android.gms.tasks.Task

private const val DRIVE_SCOPE = "https://www.googleapis.com/auth/drive"
private const val PERSONAL_SCOPE = "https://www.googleapis.com/auth/drive.appdata"
private const val DRIVE_READONLY = "https://www.googleapis.com/auth/drive.readonly"
private const val CONNECTED = "connected"
private const val GRANTED_SCOPE = "granted_scope"
private const val PERSONAL_GRANTED = "personal_scope"

@TauriPlugin
class DrivePlugin(private val activity: Activity) : Plugin(activity) {
    private val context = activity.applicationContext
    private val preferences = context.getSharedPreferences("feoms-drive", Context.MODE_PRIVATE)
    private val client by lazy { Identity.getAuthorizationClient(context) }
    private val scopes = listOf(Scope(DRIVE_SCOPE), Scope(PERSONAL_SCOPE))
    private val authorization = AuthorizationRequest.builder()
        .setRequestedScopes(scopes)
        .setOptOutIncludingGrantedScopes(true)
        .build()
    private val audioAuthorization = AuthorizationRequest.builder()
        .setRequestedScopes(listOf(Scope(DRIVE_SCOPE)))
        .setOptOutIncludingGrantedScopes(true)
        .build()

    // Commands and Play Services task completions both run on the main thread.
    private var activeOperation: Invoke? = null
    private var presenting: Activity? = null
    private var lastAccessToken: String? = null
    private val connected: Boolean
        get() = preferences.getBoolean(CONNECTED, false)
    private val hasFullScope: Boolean
        get() = connected && preferences.getString(GRANTED_SCOPE, null) == DRIVE_SCOPE
    private val needsReconnect: Boolean
        get() = connected && !hasFullScope

    @Command
    fun status(invoke: Invoke) = activity.runOnUiThread {
        resolveStatus(invoke)
    }

    @Command
    fun connect(invoke: Invoke) = activity.runOnUiThread {
        if (!start(invoke)) return@runOnUiThread
        complete(invoke, { client.authorize(authorization) }) { result ->
            val resolution = result.pendingIntent
            if (resolution == null) {
                acceptConnection(invoke, result)
                return@complete
            }

            val host = presentingActivity(invoke)
            if (host == null || host.isFinishing || host.isDestroyed) {
                reject(invoke, "Google Drive consent requires an open FEOMS window.", "DRIVE_NO_WINDOW")
                return@complete
            }

            presenting = host
            startIntentSenderForResult(
                invoke,
                IntentSenderRequest.Builder(resolution).build(),
                "consentResult",
            )
        }
    }

    @ActivityCallback
    fun consentResult(invoke: Invoke, result: ActivityResult) {
        if (activeOperation !== invoke) return
        presenting = null
        val data = result.data
        try {
            when {
                result.resultCode != Activity.RESULT_OK ->
                    reject(invoke, "Google Drive authorization was cancelled.", "DRIVE_CANCELED")
                data == null ->
                    reject(invoke, "Google Drive authorization returned no result.", "DRIVE_AUTH_FAILED")
                else -> acceptConnection(invoke, client.getAuthorizationResultFromIntent(data))
            }
        } catch (e: ApiException) {
            rejectGoogleError(invoke, e)
        } catch (_: RuntimeException) {
            reject(invoke, "Google Drive authorization could not be completed.", "DRIVE_AUTH_FAILED")
        }
    }

    override fun onDestroy(activity: AppCompatActivity) {
        if (presenting === activity) {
            activeOperation?.let {
                // Tauri handles a destroyed window for contextual invocations.
                if (it.isContextual) finish() else reject(it, "The FEOMS window closed.", "DRIVE_NO_WINDOW")
            }
        }
    }

    @Command
    fun token(invoke: Invoke) = activity.runOnUiThread {
        if (!start(invoke)) return@runOnUiThread
        if (!hasFullScope) {
            rejectReconnect(invoke)
            return@runOnUiThread
        }

        val request = if (preferences.getBoolean(PERSONAL_GRANTED, false)) authorization else audioAuthorization
        complete(invoke, { client.authorize(request) }) { result ->
            val token = driveAccessToken(result)
            if (token == null) {
                lastAccessToken = null
                preferences.edit().remove(PERSONAL_GRANTED)
                    .apply { if (request == audioAuthorization) remove(GRANTED_SCOPE) }.apply()
                rejectReconnect(invoke)
                return@complete
            }
            preferences.edit().putBoolean(PERSONAL_GRANTED, result.grantedScopes.contains(PERSONAL_SCOPE)).apply()
            lastAccessToken = token
            finish()
            invoke.resolve(JSObject().put("token", token))
        }
    }

    @Command
    fun invalidate(invoke: Invoke) = activity.runOnUiThread {
        if (!start(invoke)) return@runOnUiThread
        val token = lastAccessToken
        if (token == null) {
            finish()
            invoke.resolve(JSObject())
            return@runOnUiThread
        }

        val request = ClearTokenRequest.builder().setToken(token).build()
        complete(invoke, { client.clearToken(request) }) {
            lastAccessToken = null
            finish()
            invoke.resolve(JSObject())
        }
    }

    @Command
    fun disconnect(invoke: Invoke) = activity.runOnUiThread {
        if (!connected) {
            if (available(invoke)) resolveStatus(invoke)
            return@runOnUiThread
        }
        if (!start(invoke)) return@runOnUiThread

        val request = RevokeAccessRequest.builder().setScopes(scopes + Scope(DRIVE_READONLY)).build()
        complete(invoke, { client.revokeAccess(request) }) {
            clearConnection()
            finish()
            resolveStatus(invoke)
        }
    }

    private fun acceptConnection(invoke: Invoke, result: AuthorizationResult) {
        val token = driveAccessToken(result)
        if (token == null) {
            reject(invoke, "Google Drive access was not granted.", "DRIVE_SCOPE_REQUIRED")
            return
        }

        preferences.edit().putBoolean(CONNECTED, true).putString(GRANTED_SCOPE, DRIVE_SCOPE)
            .putBoolean(PERSONAL_GRANTED, result.grantedScopes.contains(PERSONAL_SCOPE)).apply()
        lastAccessToken = token
        finish()
        resolveStatus(invoke)
    }

    private fun driveAccessToken(result: AuthorizationResult): String? {
        if (result.hasResolution() || !result.grantedScopes.contains(DRIVE_SCOPE)) return null
        return result.accessToken?.takeIf(String::isNotBlank)
    }

    private fun clearConnection() {
        lastAccessToken = null
        preferences.edit().remove(CONNECTED).remove(GRANTED_SCOPE).remove(PERSONAL_GRANTED).apply()
    }

    private fun configured(): Boolean = BuildConfig.GOOGLE_DRIVE_CONFIGURED &&
        GoogleApiAvailability.getInstance().isGooglePlayServicesAvailable(context) == ConnectionResult.SUCCESS

    private fun resolveStatus(invoke: Invoke) {
        val configured = configured()
        invoke.resolve(
            JSObject()
                .put("configured", configured)
                .put("connected", configured && hasFullScope)
                .put("personal_scope", configured && hasFullScope && preferences.getBoolean(PERSONAL_GRANTED, false))
                .put("needs_reconnect", configured && needsReconnect),
        )
    }

    private fun start(invoke: Invoke): Boolean {
        if (!available(invoke)) return false
        if (!configured()) {
            invoke.reject("Google Drive is unavailable for this FEOMS build or device.", "DRIVE_NOT_CONFIGURED")
            return false
        }
        activeOperation = invoke
        return true
    }

    private fun available(invoke: Invoke): Boolean {
        if (activeOperation != null) {
            invoke.reject("Another Google Drive authorization operation is in progress.", "DRIVE_BUSY")
            return false
        }
        return true
    }

    private fun <T> complete(invoke: Invoke, request: () -> Task<T>, accept: (T) -> Unit) {
        try {
            request().addOnCompleteListener { task ->
                if (activeOperation !== invoke) return@addOnCompleteListener
                try {
                    if (task.isSuccessful) accept(task.result) else rejectGoogleError(invoke, task.exception)
                } catch (_: RuntimeException) {
                    rejectGoogleError(invoke, null)
                }
            }
        } catch (_: RuntimeException) {
            rejectGoogleError(invoke, null)
        }
    }

    private fun rejectGoogleError(invoke: Invoke, error: Exception?) {
        when ((error as? ApiException)?.statusCode) {
            CommonStatusCodes.DEVELOPER_ERROR -> reject(
                invoke,
                "Google Drive requires an Android OAuth client matching this app's package and signing certificate.",
                "DRIVE_NOT_CONFIGURED",
            )
            CommonStatusCodes.CANCELED ->
                reject(invoke, "Google Drive authorization was cancelled.", "DRIVE_CANCELED")
            else -> reject(invoke, "Google Drive authorization could not be completed.", "DRIVE_AUTH_FAILED")
        }
    }

    private fun reject(invoke: Invoke, message: String, code: String) {
        finish()
        invoke.reject(message, code)
    }

    private fun rejectReconnect(invoke: Invoke) = reject(
        invoke,
        "Reconnect Google Drive in FEOMS to grant folder write access.",
        "DRIVE_RECONNECT_REQUIRED",
    )

    private fun finish() {
        activeOperation = null
        presenting = null
    }
}
