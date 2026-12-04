package app.feoms.player

import android.media.AudioManager
import android.os.Bundle
import androidx.activity.enableEdgeToEdge

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    volumeControlStream = AudioManager.STREAM_MUSIC
  }
}
