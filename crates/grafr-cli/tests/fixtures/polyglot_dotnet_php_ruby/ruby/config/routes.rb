Rails.application.routes.draw do
  namespace :api do
    resources :orders
    post '/refunds', to: 'orders#create'
  end
end
