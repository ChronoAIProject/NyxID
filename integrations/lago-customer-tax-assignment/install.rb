# frozen_string_literal: true
# SPDX-License-Identifier: AGPL-3.0-only
require "digest"
root = ARGV.fetch(0, "/app")
path = File.join(root, "app/services/customers/apply_taxes_service.rb")
expected = "5def073825c30685a434e545ca9d1666379261ad52a9911d55e2a691a8f1ecc9"
raise "Unsupported Lago customer-tax source" unless Digest::SHA256.file(path).hexdigest == expected
routes = File.join(root, "config/routes.rb")
text = File.read(routes)
anchor = "      resources :taxes, param: :code, code: /.*/"
raise "Unsupported Lago route source" unless text.scan(anchor).length == 1
addition = <<~RUBY
      namespace :nyxid do
        get "customer_tax_assignment/capabilities", to: "/api/v1/nyxid_customer_tax_assignments#capabilities"
        post "customer_tax_assignments", to: "/api/v1/nyxid_customer_tax_assignments#create"
        get "customer_tax_assignments/:operation_id", to: "/api/v1/nyxid_customer_tax_assignments#show"
      end
RUBY
raise "Customer-tax routes already installed" if text.include?("customer_tax_assignment/capabilities")
File.write(routes, text.sub(anchor, addition + anchor))
