// Every page loads this. See config/importmap.toml for where modules come from.
import "@hotwired/turbo-rails"
import "controllers"
import "trix"
import "@rails/actiontext"

// Lets the server show times, and read them in forms, as the clocks here have them.
const { timeZone } = Intl.DateTimeFormat().resolvedOptions()
document.cookie = `time_zone=${timeZone}; path=/; max-age=31536000; samesite=lax`
