# Files from other projects

These files are served to browsers as they are, so that apps have Hotwire and an editor without a CDN
or npm.

| File | Project | Version | Source | Copyright |
| --- | --- | --- | --- | --- |
| `turbo.js` | [Turbo for Rails](https://github.com/hotwired/turbo-rails), which contains [Turbo](https://github.com/hotwired/turbo) and [Action Cable](https://github.com/rails/rails/tree/main/actioncable) | 8.0.23 | npm `@hotwired/turbo-rails`, `app/assets/javascripts/turbo.js` | © 37signals LLC |
| `actioncable.js` | [Action Cable](https://github.com/rails/rails/tree/main/actioncable) | 8.0.200 | npm `@rails/actioncable`, `app/assets/javascripts/actioncable.esm.js` | © 37signals LLC |
| `activestorage.js` | [Active Storage](https://github.com/rails/rails/tree/main/activestorage), which contains [SparkMD5](https://github.com/satazor/js-spark-md5) (© André Cruz, WTFPL or MIT) | 8.1.401 | npm `@rails/activestorage`, `app/assets/javascripts/activestorage.esm.js` | © 37signals LLC |
| `stimulus.js` | [Stimulus](https://github.com/hotwired/stimulus) | 3.2.2 | npm `@hotwired/stimulus`, `dist/stimulus.js` | © Basecamp, LLC |
| `trix.js` | [Trix](https://github.com/basecamp/trix), which contains [DOMPurify](https://github.com/cure53/DOMPurify) 3.5.1 (© Cure53 and other contributors, [Apache License 2.0 or Mozilla Public License 2.0](https://github.com/cure53/DOMPurify/blob/3.5.1/LICENSE)) | 2.1.21 | npm `trix`, `dist/trix.esm.min.js`, without its last line, the name of a source map | © 37signals, LLC |
| `trix.css` | [Trix](https://github.com/basecamp/trix) | 2.1.21 | npm `trix`, `dist/trix.css` | © 37signals, LLC |
| `actiontext.js` | [Action Text](https://github.com/rails/rails/tree/main/actiontext), which contains Active Storage and SparkMD5, see above | 8.1.401 | npm `@rails/actiontext`, `app/assets/javascripts/actiontext.esm.js` | © 37signals LLC |

`stimulus-loading.js` is part of noolara.

## MIT License

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
associated documentation files (the "Software"), to deal in the Software without restriction,
including without limitation the rights to use, copy, modify, merge, publish, distribute,
sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or
substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT
NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT
OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
