import { Controller } from "@hotwired/stimulus"

// Shows a time where the reader is, not where the server is: <time datetime="..." data-controller="time">
export default class extends Controller {
  connect() {
    const format = new Intl.DateTimeFormat(document.documentElement.lang, { dateStyle: "long", timeStyle: "short" })
    this.element.textContent = format.format(new Date(this.element.dateTime))
  }
}
